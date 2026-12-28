//! A ground station's relay lane with one drone on the far end that runs the
//! drone's REAL relay authorization (`ados_mavlink_router::aux_rpc_handler::
//! authorize`) before answering. Shared by every test of a relayed caller, so
//! a caller that forgets its ticket fails the way it would against an
//! aircraft instead of passing against a stub that answers anything.

use std::sync::Arc;
use std::time::Duration;

use ados_link_model::relay_offer::{self, SecretStanding};
use ados_link_model::sealed::generate_keypair;
use ados_protocol::aux_egress::AuxEgress;
use ados_protocol::aux_mux::{self, AuxChannel};
use ados_protocol::aux_rpc::{self, RpcMethod};
use ados_protocol::aux_rpc_proxy::AuxRpcProxy;
use ados_protocol::relay_ticket::refusal_body;
use tokio::net::UdpSocket;

/// A 32-byte relay secret, hex, as the ground station issues one.
pub const SECRET: &str = "5f1c0e2a9b7d4c3e8a6f0b1d2c3e4f5a6b7c8d9e0f1a2b3c4d5e6f708192a3b4";

/// One request the drone received and how it answered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub method: RpcMethod,
    pub path: Vec<u8>,
    pub body: Vec<u8>,
    pub status: u16,
}

/// The ground station's end of the lane, and what the drone saw.
pub struct TestDrone {
    pub proxy: Arc<AuxRpcProxy>,
    pub seen: Arc<parking_lot::Mutex<Vec<Seen>>>,
}

/// Start a drone called `device_id` holding `held` as its relay secret.
/// It answers 200 to every request `authorize` admits and 401 to the rest,
/// and takes a secret sealed to its key as the real one does.
pub async fn spawn(device_id: &'static str, held: Option<&'static str>) -> TestDrone {
    let key = generate_keypair();
    let mut held = held.map(str::to_string);
    let radio = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = radio.local_addr().unwrap().port();
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(("127.0.0.1", port)).await.unwrap();
    let proxy = Arc::new(AuxRpcProxy::with_timeout(
        AuxEgress::connected_for_test(sock),
        Duration::from_secs(2),
    ));
    let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));

    let ground = Arc::clone(&proxy);
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        let mut reassembler = aux_rpc::RequestReassembler::new();
        while let Ok((n, _)) = radio.recv_from(&mut buf).await {
            let Ok((AuxChannel::Request, payload)) = aux_mux::decode(&buf[..n]) else {
                continue;
            };
            let Ok(fragment) = aux_rpc::decode_request_fragment(payload) else {
                continue;
            };
            if fragment.target != device_id.as_bytes() {
                continue;
            }
            let aux_rpc::ReassemblyOutcome::Complete(request) =
                reassembler.push(&fragment, std::time::Instant::now())
            else {
                continue;
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            let judged = ados_mavlink_router::aux_rpc_handler::authorize(
                held.as_deref(),
                &request,
                device_id,
                now,
            );
            let (status, body) = match judged {
                Err(e) => (401, refusal_body(e.reason())),
                Ok(_) if request.path != super::DRONE_RELAY_SECRET_PATH => (200, Vec::new()),
                Ok(_) if request.method == RpcMethod::Get => {
                    let standing = SecretStanding {
                        held: held.is_some(),
                        key: hex::encode(key.public),
                    };
                    (200, serde_json::to_vec(&standing).unwrap())
                }
                Ok(_) => match serde_json::from_slice(&request.body)
                    .ok()
                    .and_then(|offer| relay_offer::open(&key, device_id, &offer).ok())
                {
                    Some(secret) => {
                        held.get_or_insert(secret);
                        (200, Vec::new())
                    }
                    None => (400, Vec::new()),
                },
            };
            log.lock().push(Seen {
                method: request.method,
                path: request.path.clone(),
                body: request.body.clone(),
                status,
            });
            let symbols = aux_rpc::split_response(&body).unwrap();
            let total = symbols.symbols.len() as u16;
            for (index, symbol) in symbols.symbols.iter().enumerate() {
                let fragment = aux_rpc::encode_response_fragment(
                    device_id.as_bytes(),
                    request.id,
                    status,
                    index as u16,
                    total,
                    symbols.oti,
                    symbol,
                )
                .unwrap();
                ground
                    .dispatch_response(&aux_rpc::decode_response(&fragment).unwrap())
                    .await;
            }
        }
    });
    TestDrone { proxy, seen }
}

/// An uplink no drone answers on: a drone on another fleet's ground
/// `link_id` never hears it. Short call timeout; nothing reads the far
/// end, which stays bound so a send never fails outright.
pub async fn unheard_lane() -> Arc<AuxRpcProxy> {
    let far_end = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = far_end.local_addr().unwrap().port();
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    sock.connect(("127.0.0.1", port)).await.unwrap();
    tokio::spawn(async move {
        // Held, never read, for the life of the runtime.
        let _far_end = far_end;
        std::future::pending::<()>().await;
    });
    Arc::new(AuxRpcProxy::with_timeout(
        AuxEgress::connected_for_test(sock),
        Duration::from_millis(300),
    ))
}
