//! Asking the ground station for a slot: its challenge first, then the join
//! sealed under it.

use std::net::Ipv4Addr;
use std::time::Duration;

use ados_link_model::join_seal::{relay_proof, seal_request};
use ados_protocol::fleet_join::{
    public_key, JoinAnswer, JoinChallenge, JoinRefusal, JoinReply, JoinRequest, SealedAnswer,
    E_JOIN_BUSY, E_JOIN_CHALLENGE, E_JOIN_SEAL, JOIN_ROUTE,
};
use ados_protocol::loopback_http::{exchange, Request};

use super::{files, JoinHost, Joiner};

/// How long the ground station has to take the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

const UNKNOWN_KEY: &str = "This ground station cannot read this drone's join. It was set up again since the join file was made, or it is another one. Create a new join file and copy it to the drone.";

/// The ground station a drone asks.
pub(super) struct Station<'a> {
    pub(super) addr: Ipv4Addr,
    /// Its public key, as the join file names it.
    pub(super) key: &'a str,
}

/// What a drone shows for itself.
pub(super) struct Proof<'a> {
    /// The key to register.
    pub(super) api_key: &'a str,
    pub(super) token: &'a str,
    /// The key registered before.
    pub(super) registered_key: Option<String>,
}

/// How the ground station answered.
pub(super) enum Reply {
    Admitted(JoinAnswer),
    Refused(String),
    /// Something answered that did not prove to be the ground station.
    Unsealed(String),
    Silent,
}

impl<H: JoinHost> Joiner<H> {
    /// Ask `station` to register this drone at its address `addr`.
    pub(super) async fn ask(
        &self,
        station: &Station<'_>,
        addr: Ipv4Addr,
        proof: Proof<'_>,
    ) -> Reply {
        let Some(gs_key) = public_key(station.key) else {
            return Reply::Refused(UNKNOWN_KEY.into());
        };
        let given = match self.call(station.addr, "GET", None).await {
            None => return Reply::Silent,
            Some((200, body)) => serde_json::from_slice::<JoinChallenge>(&body),
            Some((_, body)) => return unsealed(station.addr, &body),
        };
        let Ok(JoinChallenge { challenge, .. }) = given else {
            return unsealed(station.addr, b"");
        };
        let device_id = self.host.device_id();
        let hostname = self.host.hostname();
        let request = JoinRequest {
            name: if hostname.trim().is_empty() {
                device_id.clone()
            } else {
                hostname
            },
            device_id,
            addr,
            api_key: proof.api_key.to_string(),
            token: proof.token.to_string(),
            registered_key: proof.registered_key.filter(|key| key != proof.api_key),
            relay_proof: files::read_key(&self.paths.relay_secret)
                .map(|secret| relay_proof(&secret, &gs_key, &challenge)),
        };
        let Ok((message, answer_key)) = seal_request(&gs_key, &challenge, &request) else {
            return Reply::Refused(UNKNOWN_KEY.into());
        };
        let message = serde_json::to_vec(&message).expect("a sealed join is plain strings");
        let Some((_, body)) = self.call(station.addr, "POST", Some(&message)).await else {
            return Reply::Silent;
        };
        // Only what opens was said by the ground station.
        let sealed = serde_json::from_slice::<SealedAnswer>(&body).ok();
        match sealed.and_then(|sealed| answer_key.open(&sealed).ok()) {
            Some(JoinReply::Admitted(answer)) => Reply::Admitted(answer),
            Some(JoinReply::Refused(refusal)) => Reply::Refused(refusal.detail),
            None => unsealed(station.addr, &body),
        }
    }

    async fn call(
        &self,
        gs_addr: Ipv4Addr,
        method: &str,
        json: Option<&[u8]>,
    ) -> Option<(u16, Vec<u8>)> {
        let request = Request {
            method,
            path: JOIN_ROUTE,
            headers: &[],
            json,
        };
        exchange(self.host.endpoint(gs_addr), CONNECT_TIMEOUT, &request).await
    }
}

/// An answer nobody sealed. Anyone on the network may have sent it, so only the
/// refusals the ground station does send that way are told apart, in this
/// drone's own words. They change nothing but the status.
fn unsealed(gs_addr: Ipv4Addr, body: &[u8]) -> Reply {
    let refusal = serde_json::from_slice::<JoinRefusal>(body).ok();
    match refusal.as_ref().map(|refusal| refusal.error.as_str()) {
        Some(E_JOIN_CHALLENGE) => Reply::Silent,
        Some(E_JOIN_SEAL) => Reply::Unsealed(UNKNOWN_KEY.into()),
        Some(E_JOIN_BUSY) => Reply::Unsealed(
            "The ground station refused this drone too often. It asks again by itself.".into(),
        ),
        _ => Reply::Unsealed(format!(
            "{gs_addr} does not answer like this drone's ground station."
        )),
    }
}
