//! Asking a fleet drone something: over the hotspot, where each side proves that
//! it holds the drone's key ([`ados_fleet_link`]), or over the radio with a relay
//! ticket.
//!
//! A drone can be set to take only signed writes (`security.hmac_enabled`), with
//! a secret it hands to nobody, so this station cannot sign. Such a drone still
//! answers reads on the hotspot. Its writes go over the radio while it is heard
//! there, where the relay ticket stands in for the signature; without the radio
//! they are refused with [`SIGNS_WRITES`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ados_control_core::proxy_auth::is_unsigned_write_refusal;
use ados_fleet_link::{Peer, Station};
use ados_groundlink::FleetSlot;
use ados_link_model::encoder::VideoTier;
use ados_protocol::aux_rpc::{RequestParts, RpcMethod};
use ados_protocol::aux_rpc_proxy::AuxRpcProxy;
use bytes::Bytes;
use http::Method;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::routes::gs_fleet_slot::mint_ticket;

/// The code of a write refused because the drone takes only signed ones.
pub const SIGNS_WRITES: &str = "E_DRONE_SIGNS_WRITES";
/// The same in words for an operator.
pub const SIGNS_WRITES_MESSAGE: &str = "This drone accepts only signed changes, which this ground \
     station cannot make. Turn off security.hmac_enabled on the drone, or change it there.";
/// How long a drone that refused an unsigned write is not sent another. Its
/// operator may turn signing off at any time.
const SIGNS_FOR: Duration = Duration::from_secs(60);

/// The largest answer read from a drone.
const MAX_ANSWER: usize = 1024 * 1024;

/// A drone's own API on the hotspot and the key it holds.
#[derive(Clone, PartialEq, Eq)]
pub struct LanPeer {
    pub device_id: String,
    pub addr: SocketAddr,
    pub api_key: String,
}

impl LanPeer {
    /// The peer `slot` names; `None` for a drone that never joined a hotspot.
    pub fn of(slot: &FleetSlot) -> Option<Self> {
        let lan = slot.lan.as_ref()?;
        Some(Self {
            device_id: slot.device_id.clone(),
            addr: (lan.addr, ados_control_core::paths::FRONT_TCP_PORT).into(),
            api_key: lan.api_key.clone(),
        })
    }

    /// The same as the hotspot client names it.
    pub fn link(&self) -> Peer {
        Peer::new(self.addr, &self.api_key)
    }
}

/// A drone's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub status: u16,
    /// `null` when the body was not JSON.
    pub body: Value,
}

impl Answer {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Refused because the drone takes only signed writes.
    pub fn signs_writes(&self) -> bool {
        self.body
            .pointer("/detail/error/code")
            .and_then(Value::as_str)
            == Some(SIGNS_WRITES)
    }

    fn needs_signature() -> Self {
        Self {
            status: 403,
            body: json!({"detail": {"error": {
                "code": SIGNS_WRITES,
                "message": SIGNS_WRITES_MESSAGE,
            }}}),
        }
    }

    /// Why the drone refused, in its own words.
    pub fn reason(&self) -> String {
        let detail = self.body.get("detail").unwrap_or(&Value::Null);
        detail
            .as_str()
            .or_else(|| detail.pointer("/error/message").and_then(Value::as_str))
            .map_or_else(
                || format!("The drone answered with status {}.", self.status),
                str::to_string,
            )
    }
}

/// The client every hotspot request goes through, and which drones refuse its
/// writes.
#[derive(Clone, Default)]
pub struct DroneHttp {
    station: Arc<Station>,
    signers: Arc<Mutex<HashMap<String, Signer>>>,
}

/// A drone that takes only signed writes.
struct Signer {
    refused_at: Instant,
    sends: Option<Sends>,
}

/// What a drone whose tier cannot be set streams by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sends {
    pub tier: VideoTier,
    /// It encodes full quality at all times.
    pub dual: bool,
}

impl DroneHttp {
    /// The client itself, for a stream or a request that is passed on.
    pub fn station(&self) -> &Station {
        &self.station
    }

    /// Whether `device_id` takes only signed writes, as far as it has said.
    pub fn signs(&self, device_id: &str) -> bool {
        self.signers.lock().contains_key(device_id)
    }

    /// Keep what a drone that signs says it streams.
    pub fn note_sends(&self, device_id: &str, sends: Sends) {
        if let Some(signer) = self.signers.lock().get_mut(device_id) {
            signer.sends = Some(sends);
        }
    }

    pub fn sends(&self, device_id: &str) -> Option<Sends> {
        self.signers.lock().get(device_id)?.sends
    }

    /// Forget every drone `keep` refuses.
    pub fn retain(&self, keep: impl Fn(&str) -> bool) {
        self.signers.lock().retain(|id, _| keep(id));
    }

    /// Take from the answer to a write whether the drone signs.
    fn note_write(&self, device_id: &str, refused: bool) {
        let mut signers = self.signers.lock();
        if !refused {
            signers.remove(device_id);
            return;
        }
        let refused_at = Instant::now();
        match signers.get_mut(device_id) {
            Some(signer) => signer.refused_at = refused_at,
            None => {
                tracing::info!(device_id, "fleet_drone_takes_only_signed_writes");
                let signer = Signer {
                    refused_at,
                    sends: None,
                };
                signers.insert(device_id.to_string(), signer);
            }
        }
    }

    /// One request to `peer`, given up on after `timeout`. A write to a drone
    /// that just refused an unsigned one is refused here.
    pub async fn call(
        &self,
        peer: &LanPeer,
        method: Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Answer, String> {
        let write = method != Method::GET;
        if write {
            let signers = self.signers.lock();
            let signer = signers.get(&peer.device_id);
            if signer.is_some_and(|s| s.refused_at.elapsed() < SIGNS_FOR) {
                return Ok(Answer::needs_signature());
            }
        }
        let body = body.map(|b| Bytes::from(b.to_string()));
        let link = peer.link();
        let exchange = self.station.call(&link, method, path, body, MAX_ANSWER);
        let answer = tokio::time::timeout(timeout, exchange)
            .await
            .map_err(|_| "the drone did not answer in time".to_string())?
            .map_err(|e| e.to_string())?;
        let status = answer.status.as_u16();
        if write {
            let refused = status == 401 && is_unsigned_write_refusal(&answer.body);
            self.note_write(&peer.device_id, refused);
            if refused {
                return Ok(Answer::needs_signature());
            }
        }
        Ok(Answer {
            status,
            body: serde_json::from_slice(&answer.body).unwrap_or(Value::Null),
        })
    }
}

/// Ask the drone on `slot` over the radio relay, which bounds the call itself.
pub async fn call_by_radio(
    proxy: &AuxRpcProxy,
    slot: &FleetSlot,
    method: RpcMethod,
    path: &str,
    body: Option<&Value>,
) -> Result<Answer, String> {
    let body = body.map(Value::to_string).unwrap_or_default();
    let ticket = mint_ticket(
        std::slice::from_ref(slot),
        &slot.device_id,
        method,
        path.as_bytes(),
        body.as_bytes(),
    )
    .ok_or("this ground station holds no relay secret for the drone")?;
    let answer = proxy
        .call_request(
            slot.device_id.as_bytes(),
            method,
            &RequestParts {
                path: path.as_bytes(),
                content_type: b"application/json",
                ticket: ticket.as_bytes(),
                body: body.as_bytes(),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    Ok(Answer {
        status: answer.status,
        body: serde_json::from_slice(&answer.body).unwrap_or(Value::Null),
    })
}

/// The radio relay to one drone.
#[derive(Clone)]
pub struct Relay {
    pub proxy: Arc<AuxRpcProxy>,
    pub slot: FleetSlot,
}

/// The way to one drone.
#[derive(Clone)]
pub enum Lane {
    /// The hotspot, and the relay for the writes of a drone that signs while it
    /// is heard on the radio too.
    Lan(DroneHttp, LanPeer, Option<Box<Relay>>),
    Radio(Arc<AuxRpcProxy>, FleetSlot),
}

impl Lane {
    /// Whether writes on this hotspot lane go over the radio.
    pub fn writes_by_radio(&self) -> bool {
        matches!(self, Self::Lan(http, peer, Some(_)) if http.signs(&peer.device_id))
    }

    /// `timeout` bounds a hotspot call; the relay has its own bound.
    pub async fn get(&self, path: &str, timeout: Duration) -> Result<Answer, String> {
        match self {
            Self::Lan(http, peer, _) => http.call(peer, Method::GET, path, None, timeout).await,
            Self::Radio(proxy, slot) => {
                call_by_radio(proxy, slot, RpcMethod::Get, path, None).await
            }
        }
    }

    pub async fn post(
        &self,
        path: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<Answer, String> {
        let methods = (Method::POST, RpcMethod::Post);
        self.write(methods, path, Some(body), timeout).await
    }

    pub async fn delete(&self, path: &str, timeout: Duration) -> Result<Answer, String> {
        let methods = (Method::DELETE, RpcMethod::Delete);
        self.write(methods, path, None, timeout).await
    }

    async fn write(
        &self,
        (method, by_radio): (Method, RpcMethod),
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Answer, String> {
        let (proxy, slot) = match self {
            Self::Lan(http, peer, relay) => {
                let answer = http.call(peer, method, path, body, timeout).await?;
                match relay {
                    Some(relay) if answer.signs_writes() => (&relay.proxy, &relay.slot),
                    _ => return Ok(answer),
                }
            }
            Self::Radio(proxy, slot) => (proxy, slot),
        };
        call_by_radio(proxy, slot, by_radio, path, body).await
    }
}
