//! The drone task against a scripted ground station. The two real halves
//! together are tested in `ados-control` (`tests/fleet_join.rs`).

use std::sync::{Arc, Mutex};

use ados_link_model::join_seal::StationKey;
use ados_protocol::fleet_join::{
    mint_token, JoinAnswer, JoinRefusal, JoinReply, JoinRequest, E_JOIN_SEAL, JOIN_FILE_VERSION,
    MAX_USES,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

mod answers;
mod switch;

const GS: Ipv4Addr = Ipv4Addr::new(192, 168, 4, 1);

/// What the fake machine was asked to do.
#[derive(Default)]
struct Machine {
    hostname: String,
    addr: Option<Ipv4Addr>,
    config: Vec<(String, serde_json::Value)>,
    networks: Vec<String>,
    settled: Vec<String>,
    may_move: bool,
    /// Whether a scan finds the network.
    in_range: bool,
    scans: usize,
    /// Held by a test while a scan runs.
    scanning: Option<Arc<tokio::sync::Barrier>>,
    activations: usize,
    /// Whether the network takes the drone, and whether it is on it.
    takes: bool,
    on_network: bool,
    /// The slot, fleet and key each radio setup offered carried.
    radios: Vec<(u8, u16, Option<[u8; 64]>)>,
    radio_waits: bool,
    wifi: Option<String>,
    link: Option<u64>,
    /// Held by a test while the radio setup is being installed.
    installing: Option<Arc<tokio::sync::Barrier>>,
}

struct FakeHost {
    machine: Arc<Mutex<Machine>>,
    endpoint: SocketAddr,
}

#[async_trait]
impl JoinHost for FakeHost {
    fn device_id(&self) -> String {
        "drone-00ab".into()
    }
    fn hostname(&self) -> String {
        self.machine.lock().unwrap().hostname.clone()
    }
    async fn set_hostname(&self, name: &str) {
        self.machine.lock().unwrap().hostname = name.into();
    }
    async fn save_network(&self, file: &JoinFile) -> Result<(), String> {
        let mut machine = self.machine.lock().unwrap();
        if let Some(why) = &machine.wifi {
            return Err(why.clone());
        }
        machine.networks.push(file.ssid.clone());
        Ok(())
    }
    async fn link_may_drop(&self) -> bool {
        self.machine.lock().unwrap().may_move
    }
    async fn on_fleet_network(&self) -> bool {
        self.machine.lock().unwrap().on_network
    }
    async fn network_in_range(&self, _ssid: &str) -> bool {
        let scanning = {
            let mut machine = self.machine.lock().unwrap();
            machine.scans += 1;
            machine.scanning.clone()
        };
        if let Some(done) = scanning {
            done.wait().await;
        }
        self.machine.lock().unwrap().in_range
    }
    async fn activate_network(&self) -> Result<(), String> {
        let mut machine = self.machine.lock().unwrap();
        machine.activations += 1;
        machine.on_network = machine.takes;
        if machine.takes {
            Ok(())
        } else {
            Err("no answer".into())
        }
    }
    async fn write_config(&self, key: &str, value: serde_json::Value) -> Result<(), String> {
        let mut machine = self.machine.lock().unwrap();
        machine.config.push((key.into(), value));
        Ok(())
    }
    async fn apply_country(&self) {}
    fn address_toward(&self, _gs_addr: Ipv4Addr) -> Option<Ipv4Addr> {
        self.machine.lock().unwrap().addr
    }
    fn link_epoch(&self) -> Option<u64> {
        self.machine.lock().unwrap().link
    }
    async fn settle_on(&self, bssid: &str) -> bool {
        let mut machine = self.machine.lock().unwrap();
        machine.settled.push(bssid.into());
        machine.may_move
    }
    async fn install_radio(&self, gs_device_id: &str, slot: u8, radio: &JoinRadio) -> bool {
        assert_eq!(gs_device_id, "ground-0001");
        let installing = self.machine.lock().unwrap().installing.clone();
        if let Some(both) = installing {
            both.wait().await;
            both.wait().await;
        }
        let mut machine = self.machine.lock().unwrap();
        machine.radios.push((slot, radio.fleet_id, radio.key()));
        !machine.radio_waits
    }
    fn endpoint(&self, _gs_addr: Ipv4Addr) -> SocketAddr {
        self.endpoint
    }
}

struct Bench {
    dir: TempDir,
    paths: JoinPaths,
    machine: Arc<Mutex<Machine>>,
    /// What the ground station answers a join with.
    says: Arc<Mutex<Says>>,
    gs: Arc<StationKey>,
    asked: Arc<Mutex<Vec<JoinRequest>>>,
    endpoint: SocketAddr,
}

const CHALLENGE: &str = "00112233445566778899aabbccddeeff";

enum Says {
    Sealed(JoinReply),
    /// A body nobody sealed, as anyone on the network could send.
    Plain(u16, String),
}

/// An admission by a ground station that holds the radio key `key`.
fn admitted(key: Option<u8>) -> JoinReply {
    JoinReply::Admitted(JoinAnswer {
        slot: 3,
        bssid: Some("02:00:00:00:00:0a".into()),
        radio: key.map(|key| JoinRadio::new(&[key; 64], 7, None)),
    })
}

fn expired() -> JoinReply {
    JoinReply::Refused(JoinRefusal {
        error: "E_JOIN_TOKEN".into(),
        detail: "This join file has expired.".into(),
    })
}

async fn bench() -> Bench {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    let paths = JoinPaths {
        boot: at("boot/ados-join.json"),
        pending: at("etc/fleet-join.json"),
        key: at("etc/fleet-join.key"),
        relay_secret: at("etc/relay-peer-secret"),
        membership: at("etc/fleet-membership.json"),
        pairing: at("etc/pairing.json"),
        config: at("etc/config.yaml"),
        status: at("run/fleet-join.json"),
    };
    std::fs::create_dir_all(at("boot")).unwrap();
    std::fs::create_dir_all(at("etc")).unwrap();

    let gs = Arc::new(StationKey::load_or_create(&at("gs.key")).unwrap());
    let says = Arc::new(Mutex::new(Says::Sealed(admitted(None))));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let (key, script, log) = (Arc::clone(&gs), Arc::clone(&says), Arc::clone(&asked));
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let raw = read_request(&mut sock).await;
            let body = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            let (code, text) = if raw.starts_with(b"GET ") {
                (200, format!(r#"{{"v":1,"challenge":"{CHALLENGE}"}}"#))
            } else {
                let message = serde_json::from_slice(&raw[body..]).unwrap();
                match (key.open(&message, CHALLENGE), &*script.lock().unwrap()) {
                    (_, Says::Plain(code, text)) => (*code, text.clone()),
                    (Err(_), _) => (
                        401,
                        format!(r#"{{"error":"{E_JOIN_SEAL}","detail":"No."}}"#),
                    ),
                    (Ok((request, answer)), Says::Sealed(reply)) => {
                        log.lock().unwrap().push(request);
                        let code = match reply {
                            JoinReply::Admitted(_) => 200,
                            JoinReply::Refused(_) => 401,
                        };
                        (code, serde_json::to_string(&answer.seal(reply)).unwrap())
                    }
                }
            };
            let reply = format!(
                "HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = sock.write_all(reply.as_bytes()).await;
        }
    });
    Bench {
        dir,
        paths,
        machine: Arc::new(Mutex::new(Machine {
            hostname: "raspberrypi".into(),
            addr: Some(Ipv4Addr::new(192, 168, 4, 21)),
            may_move: true,
            in_range: true,
            ..Default::default()
        })),
        says,
        gs,
        asked,
        endpoint,
    }
}

/// One HTTP request, up to the end of its JSON body if it has one.
async fn read_request(sock: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    while !raw.ends_with(b"}") && !(raw.starts_with(b"GET ") && raw.ends_with(b"\r\n\r\n")) {
        match sock.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    raw
}

impl Bench {
    fn joiner(&self) -> Joiner<FakeHost> {
        Joiner::new(
            self.paths.clone(),
            FakeHost {
                machine: Arc::clone(&self.machine),
                endpoint: self.endpoint,
            },
        )
    }

    fn answers(&self, reply: JoinReply) {
        *self.says.lock().unwrap() = Says::Sealed(reply);
    }

    fn join_file(&self, gs: &str) -> JoinFile {
        JoinFile {
            v: JOIN_FILE_VERSION,
            ssid: "ADOS-GS-FIELD".into(),
            psk: "correct horse".into(),
            country: "IN".into(),
            gs_device_id: gs.into(),
            gs_addr: GS,
            gs_key: hex::encode(self.gs.public()),
            token: mint_token().unwrap(),
            expires_at: 1,
            max_uses: MAX_USES,
        }
    }

    fn last_asked(&self) -> JoinRequest {
        self.asked.lock().unwrap().last().unwrap().clone()
    }

    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    fn pairing(&self) -> PairingDoc {
        PairingDoc::read(&self.paths.pairing).unwrap()
    }

    fn machine(&self) -> std::sync::MutexGuard<'_, Machine> {
        self.machine.lock().unwrap()
    }
}

#[tokio::test]
async fn a_boot_file_becomes_a_membership_and_disappears() {
    let b = bench().await;
    let file = b.join_file("ground-0001");
    file.store(&b.paths.boot).unwrap();
    let mut joiner = b.joiner();
    joiner.take_boot_file();
    assert!(!b.paths.boot.exists() && b.paths.pending.exists());

    let status = joiner.step().await.unwrap();
    assert_eq!((status.state, status.slot), (JoinState::Joined, Some(3)));
    assert!(!b.paths.pending.exists());

    let asked = b.last_asked();
    assert_eq!(asked.token, file.token);
    assert_eq!(asked.name, "ados-00ab", "an image's hostname is replaced");
    let pairing = b.pairing();
    assert!(pairing.paired);
    assert_eq!(pairing.api_key.as_deref(), Some(asked.api_key.as_str()));
    assert_eq!(pairing.owner_id.as_deref(), Some("ground-0001"));
    let member = FleetMembership::load(&b.paths.membership).unwrap();
    assert_eq!((member.slot, member.gs_addr), (3, GS));
    assert_eq!(member.gs_key, file.gs_key);
    assert_eq!(asked.addr, Ipv4Addr::new(192, 168, 4, 21));
    let machine = b.machine();
    assert_eq!(machine.networks, ["ADOS-GS-FIELD"]);
    assert_eq!(machine.settled, ["02:00:00:00:00:0a"]);
    assert!(machine
        .config
        .contains(&("video.wfb.fleet_slot".into(), 3.into())));
    assert!(machine
        .config
        .contains(&("network.reg_reconciler.domain".into(), "IN".into())));
    let published = std::fs::read_to_string(&b.paths.status).unwrap();
    assert!(published.contains("\"joined\""));
    assert!(!published.contains(&asked.api_key) && !published.contains(&file.psk));
}

#[tokio::test]
async fn a_refused_drone_says_why_and_joins_once_it_may() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.answers(expired());
    let mut joiner = b.joiner();
    for _ in 0..3 {
        let status = joiner.step().await.unwrap();
        assert_eq!(status.state, JoinState::Refused);
        assert_eq!(
            status.reason.as_deref(),
            Some("This join file has expired.")
        );
    }
    assert!(b.paths.pending.exists());
    assert!(!b.pairing().paired, "nobody holds the key yet");
    assert_eq!(b.machine().networks.len(), 1, "saved once, not every try");
    let first_key = b.asked.lock().unwrap()[0].api_key.clone();
    b.answers(admitted(None));
    // A restart in between asks with the same key.
    assert_eq!(b.joiner().step().await.unwrap().state, JoinState::Joined);
    assert_eq!(b.last_asked().api_key, first_key);
}

#[tokio::test]
async fn out_of_range_it_saves_the_network_and_waits() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.machine().addr = None;
    let mut joiner = b.joiner();
    let status = joiner.step().await.unwrap();
    assert_eq!(status.state, JoinState::Joining);
    assert_eq!(
        status.reason.as_deref(),
        Some("Waiting for the network ADOS-GS-FIELD.")
    );
    assert_eq!(b.machine().networks.len(), 1);
    assert_eq!(b.asked(), 0);
    b.machine().addr = Some(Ipv4Addr::new(192, 168, 4, 21));
    assert_eq!(joiner.step().await.unwrap().state, JoinState::Joined);
    b.machine().addr = None;
    let status = joiner.step().await.unwrap();
    assert_eq!(
        status.reason.as_deref(),
        Some("Not on the network ADOS-GS-FIELD now.")
    );
}

#[tokio::test]
async fn a_drone_with_no_wifi_yet_says_so_and_tries_again() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.machine().wifi = Some("no adapter".into());
    let mut joiner = b.joiner();
    let status = joiner.step().await.unwrap();
    assert_eq!(status.state, JoinState::Joining);
    assert_eq!(status.reason.as_deref(), Some("no adapter"));
    b.machine().wifi = None;
    assert_eq!(joiner.step().await.unwrap().state, JoinState::Joined);
}

#[tokio::test]
async fn a_new_address_or_key_is_told_to_the_ground_station_once() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    joiner.step().await;
    assert_eq!(b.asked(), 1, "nothing changed, nothing to say");
    let first_key = b.last_asked().api_key;

    b.machine().addr = Some(Ipv4Addr::new(192, 168, 4, 57));
    joiner.step().await;
    assert_eq!(b.asked(), 2);
    assert_eq!(b.last_asked().token, "", "the token was not kept");
    assert_eq!(b.last_asked().api_key, first_key);

    pairing_store::pair_with(&b.paths.pairing, "ground-0001", "ados_rotated_key_01", 1.0).unwrap();
    joiner.step().await;
    let asked = b.last_asked();
    assert_eq!(asked.api_key, "ados_rotated_key_01");
    assert_eq!(asked.registered_key.as_deref(), Some(first_key.as_str()));

    // After a restart it says where it is, whatever it told before.
    b.joiner().step().await;
    assert_eq!(b.asked(), 4);
    assert_eq!(b.last_asked().registered_key, None);
}

#[tokio::test]
async fn an_unpaired_drone_leaves_the_fleet() {
    let b = bench().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    let mut joiner = b.joiner();
    joiner.step().await;
    std::fs::write(&b.paths.pairing, "{}").unwrap();
    assert_eq!(joiner.step().await, None);
    assert!(!b.paths.membership.exists() && !b.paths.key.exists());
    assert!(!b.paths.status.exists());
    assert_eq!(b.asked(), 1);
}

#[tokio::test]
async fn an_operators_key_stays_and_a_former_fleets_does_not() {
    let b = bench().await;
    pairing_store::pair_with(&b.paths.pairing, "operator", "ados_operator_key_1", 1.0).unwrap();
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.joiner().step().await;
    assert_eq!(b.last_asked().api_key, "ados_operator_key_1");
    assert_eq!(b.pairing().owner_id.as_deref(), Some("operator"));

    // Paired by a join: the next ground station gets a key the first never had.
    std::fs::write(&b.paths.pairing, "{}").unwrap();
    b.joiner().step().await;
    b.join_file("ground-0001").store(&b.paths.pending).unwrap();
    b.joiner().step().await;
    let first = b.last_asked().api_key;
    b.join_file("ground-0002").store(&b.paths.pending).unwrap();
    b.joiner().step().await;
    let second = b.last_asked();
    assert_ne!(second.api_key, first);
    assert_eq!(second.registered_key, None, "the old key is not passed on");
    assert_eq!(b.pairing().api_key, Some(second.api_key));
    assert_eq!(b.pairing().owner_id.as_deref(), Some("ground-0002"));
}

#[tokio::test]
async fn a_boot_file_that_cannot_be_deleted_is_not_joined_twice() {
    let b = bench().await;
    let file = b.join_file("ground-0001");
    file.store(&b.paths.boot).unwrap();
    let mut joiner = b.joiner();
    joiner.take_boot_file();
    joiner.step().await;
    // The copy is back, as on a partition that could not be written.
    file.store(&b.paths.boot).unwrap();
    let mut restarted = b.joiner();
    restarted.take_boot_file();
    assert!(!b.paths.pending.exists());
    assert_eq!(restarted.step().await.unwrap().state, JoinState::Joined);
    assert_eq!(b.last_asked().token, "");
}

#[tokio::test]
async fn an_unusable_boot_file_stays_and_is_named_in_the_status() {
    let b = bench().await;
    std::fs::write(&b.paths.boot, b"{\"v\":9}").unwrap();
    let mut joiner = b.joiner();
    joiner.take_boot_file();
    assert!(b.paths.boot.exists());
    let status = joiner.step().await.unwrap();
    assert_eq!(status.state, JoinState::Refused);
    assert!(status.reason.unwrap().contains("version 9"));
}
