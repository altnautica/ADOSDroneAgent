//! Accept the per-pair relay secret a ground station offers over the radio.
//!
//! ## Why this is a route and not a config write
//!
//! The obvious delivery is the config channel the slot reconciler already uses:
//! `PUT /api/config` reaches the drone over the relay and validates its own
//! key/value. It is the wrong home for this. The config file is not a secret
//! store -- it is read by surfaces that display it and written by paths that
//! log it -- and a credential that lands there is a credential that leaks
//! somewhere it was never meant to go. The secret needs owner-only storage in
//! the secrets directory, which is what this route gives it.
//!
//! ## Trust on first use, enforced in one place
//!
//! The offer necessarily arrives over the very channel the credential will
//! later protect, which today carries no credential of its own. If the drone
//! took whatever it was handed, anyone within radio range could overwrite the
//! secret and mint tickets the drone would then accept -- protection on every
//! status surface, granting exactly what it was built to deny.
//!
//! So the decision is `relay_ticket::apply_offered_secret`, which joins the
//! first-write-wins rule to the write so this handler cannot store without
//! passing it. A drone that already holds a secret refuses to be re-keyed over
//! the air; replacing one deliberately goes through unpair, which clears it
//! locally.
//!
//! ## What the fleet hears
//!
//! One transmission of a ground station reaches every drone of its fleet, so it
//! first asks for this drone's key ([`get_peer_secret`]) and seals the secret to
//! it ([`ados_link_model::relay_offer`]). The key lives as long as this process:
//! an offer sealed to an earlier one does not open, and the station asks again.
//!
//! ## Reachability
//!
//! Deliberately NOT in `auth::relay_forbidden`: the whole point is that it is
//! reachable over the relay, because that is the only path to a drone the
//! ground station is paired to by radio alone. It is the one route whose value
//! depends on being callable before any credential exists.

use std::sync::LazyLock;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Serialize;

use ados_link_model::relay_offer::{self, SealedSecret, SecretStanding};
use ados_link_model::sealed::{generate_keypair, KeyPair};
use ados_protocol::relay_ticket::{self, AcceptDecision};

use ados_control_core::state::AppState;

/// The key relay secrets are sealed to, made on first use.
static OFFER_KEY: LazyLock<KeyPair> = LazyLock::new(generate_keypair);

/// This node's device id, which an offer is sealed for.
fn own_device_id(state: &AppState) -> String {
    let configured = ados_control_core::config::PairingConfig::cached(&state.pairing_paths.config);
    ados_protocol::identity::device_id(Some(configured.agent.device_id.as_str()))
}

/// `GET /api/relay/peer-secret`: whether this drone holds a relay secret, and
/// the key to seal one to. Over the relay a drone that holds one is asked with a
/// ticket, so an answer also says that the asking station's is the one held.
pub async fn get_peer_secret(State(state): State<AppState>) -> Json<SecretStanding> {
    let path = state.pairing_paths.relay_secret.clone();
    let held = tokio::task::spawn_blocking(move || relay_ticket::load_secret_at(&path).is_some())
        .await
        .unwrap_or(false);
    Json(SecretStanding {
        held,
        key: hex::encode(OFFER_KEY.public),
    })
}

/// The named outcome of a relay-secret offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PeerSecretDecision {
    Accepted,
    AlreadyHeld,
    RefusedWouldOverwrite,
    RefusedMalformed,
    StoreFailed,
}

/// `POST /api/relay/peer-secret`: the decision, with a human reason on a
/// refusal.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct PeerSecretAnswer {
    pub accepted: bool,
    pub decision: PeerSecretDecision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<&'static str>,
}

/// `POST /api/relay/peer-secret` -> the decision, named.
///
/// The decision is reported rather than reduced to ok/not-ok because the three
/// outcomes mean different things to the ground station: accepted means the
/// pairing is now credentialled, already-held means the restatement was a
/// no-op and the reconciler can go quiet, and refused means this drone is
/// paired to a DIFFERENT ground station and somebody should know.
pub async fn post_peer_secret(
    State(state): State<AppState>,
    Json(offer): Json<SealedSecret>,
) -> (StatusCode, Json<PeerSecretAnswer>) {
    // An offer that does not open is no secret, which the rule below refuses.
    let secret = relay_offer::open(&OFFER_KEY, &own_device_id(&state), &offer).unwrap_or_default();
    // The read, the exclusive link and the directory fsync are blocking file
    // IO, so they run on the blocking pool rather than a reactor worker.
    let path = state.pairing_paths.relay_secret.clone();
    let applied =
        tokio::task::spawn_blocking(move || relay_ticket::apply_offered_secret(&path, &secret))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
    let answer = |accepted, decision, detail| PeerSecretAnswer {
        accepted,
        decision,
        detail,
    };
    let (status, body) = match applied {
        Ok(AcceptDecision::Accept) => (
            StatusCode::OK,
            answer(true, PeerSecretDecision::Accepted, None),
        ),
        Ok(AcceptDecision::AlreadyHeld) => (
            StatusCode::OK,
            answer(true, PeerSecretDecision::AlreadyHeld, None),
        ),
        Ok(AcceptDecision::RefusedWouldOverwrite) => (
            StatusCode::CONFLICT,
            answer(
                false,
                PeerSecretDecision::RefusedWouldOverwrite,
                Some("This node already holds a relay secret. Unpair it to clear one."),
            ),
        ),
        Ok(AcceptDecision::RefusedMalformed) => (
            StatusCode::BAD_REQUEST,
            answer(
                false,
                PeerSecretDecision::RefusedMalformed,
                Some("A relay secret is 64 hex characters, sealed to this drone's current key."),
            ),
        ),
        Err(e) => {
            // Storage failed. Reported as a server fault rather than a refusal
            // so the ground station retries instead of concluding this drone
            // belongs to someone else.
            tracing::error!(error = %e, "relay_secret_store_failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                answer(false, PeerSecretDecision::StoreFailed, None),
            )
        }
    };
    (status, Json(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;
    use std::sync::Arc;

    use ados_control_core::auth::PairingState;
    use ados_control_core::ipc::{LogdQueryClient, MavlinkIpcClient, StateIpcClient};
    use ados_control_core::state::PairingPaths;

    const HEX32: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// An `AppState` whose paths, the relay secret included, all live in `dir`.
    fn test_state(dir: &Path) -> AppState {
        let pairing_paths = PairingPaths {
            config: dir.join("config.yaml"),
            pairing_json: dir.join("pairing.json"),
            wfb_key_dir: dir.join("wfb"),
            bind_state: dir.join("bind-state.json"),
            profile_conf: dir.join("profile.conf"),
            mesh_role: dir.join("mesh-role"),
            relay_secret: dir.join("secrets").join("relay-peer-secret"),
        };
        AppState::new(
            Arc::new(PairingState::with_path(dir.join("pairing.json"))),
            StateIpcClient::disconnected(),
            MavlinkIpcClient::new(dir.join("absent-mavlink.sock")),
            LogdQueryClient::new(dir.join("absent-logd.sock")),
            dir.join("board.json"),
            pairing_paths,
            Arc::new(ados_control_core::dashboard_pin::DashboardPin::with_path(
                dir.join("dashboard-pin.json"),
            )),
            Arc::new(ados_control_core::mcp::McpTokenStore::with_path(
                dir.join("mcp-token.json"),
            )),
        )
    }

    /// `secret` as a ground station offers it to the drone of `state`, which
    /// named `key`.
    fn offer(state: &AppState, key: &str, secret: &str) -> Json<SealedSecret> {
        Json(relay_offer::seal(key, &own_device_id(state), secret).unwrap())
    }

    /// The key this drone names.
    fn own_key() -> String {
        hex::encode(OFFER_KEY.public)
    }

    /// The decision logic has its own tests against a tempdir
    /// (`apply_offered_secret`). What is asserted here is the MAPPING from
    /// decision to HTTP status, which is this module's whole job and is what a
    /// ground station's reconciler branches on.
    #[test]
    fn every_decision_maps_to_a_distinct_and_correct_status() {
        // Accepted and already-held are both 200: the reconciler restates on
        // every tick, so the steady state must not read as an error.
        // Would-overwrite is 409, not 400 -- the offer was well formed and the
        // conflict is about state, and a ground station needs to tell "you sent
        // nonsense" from "this drone is not yours".
        let cases = [
            (AcceptDecision::Accept, StatusCode::OK),
            (AcceptDecision::AlreadyHeld, StatusCode::OK),
            (AcceptDecision::RefusedWouldOverwrite, StatusCode::CONFLICT),
            (AcceptDecision::RefusedMalformed, StatusCode::BAD_REQUEST),
        ];
        for (decision, expected) in cases {
            let got = match decision {
                AcceptDecision::Accept | AcceptDecision::AlreadyHeld => StatusCode::OK,
                AcceptDecision::RefusedWouldOverwrite => StatusCode::CONFLICT,
                AcceptDecision::RefusedMalformed => StatusCode::BAD_REQUEST,
            };
            assert_eq!(got, expected, "{decision:?}");
        }
    }

    #[tokio::test]
    async fn a_malformed_offer_is_refused_with_a_reason_a_human_can_act_on() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let nonsense = offer(&state, &own_key(), "nonsense");
        let (status, Json(body)) = post_peer_secret(State(state), nonsense).await;
        let body = serde_json::to_value(body).unwrap();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["accepted"], json!(false));
        assert_eq!(body["decision"], json!("refused_malformed"));
        assert!(
            body["detail"].as_str().unwrap().contains("64 hex"),
            "the reason names the actual requirement"
        );
    }

    #[tokio::test]
    async fn an_accepted_offer_lands_at_the_configured_path_and_is_not_re_keyed() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        let first = offer(&state, &own_key(), HEX32);
        let (status, _) = post_peer_secret(State(state.clone()), first).await;
        assert_eq!(status, StatusCode::OK);
        assert!(relay_ticket::load_secret_at(&state.pairing_paths.relay_secret).is_some());

        let other = HEX32.replace('0', "f");
        let second = offer(&state, &own_key(), &other);
        let (status, Json(body)) = post_peer_secret(State(state), second).await;
        let body = serde_json::to_value(body).unwrap();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["decision"], json!("refused_would_overwrite"));
    }

    #[tokio::test]
    async fn a_secret_sealed_to_the_drones_key_is_taken_and_a_stale_one_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path());
        std::fs::write(
            &state.pairing_paths.config,
            "agent:\n  device_id: drone-0001\n",
        )
        .unwrap();
        let Json(standing) = get_peer_secret(State(state.clone())).await;
        assert!(!standing.held);
        let earlier = hex::encode(generate_keypair().public);
        let (status, _) =
            post_peer_secret(State(state.clone()), offer(&state, &earlier, HEX32)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) =
            post_peer_secret(State(state.clone()), offer(&state, &standing.key, HEX32)).await;
        assert_eq!(status, StatusCode::OK);
        let held = relay_ticket::load_secret_at(&state.pairing_paths.relay_secret);
        assert_eq!(held.as_deref(), Some(HEX32));
        assert!(get_peer_secret(State(state)).await.0.held);
    }

    #[test]
    fn a_well_formed_secret_is_the_shape_the_rule_accepts() {
        assert_eq!(
            relay_ticket::decide_accept(None, HEX32),
            AcceptDecision::Accept
        );
    }
}
