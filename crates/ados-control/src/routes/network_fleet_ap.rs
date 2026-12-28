//! `POST /api/v1/network/fleet-ap`: move this drone to another radio of the
//! hotspot it joined.
//!
//! A ground station serves one hotspot from several radios and balances its
//! drones over them. The move costs the drone its link for a few seconds, so it
//! is refused unless the aircraft is known to be disarmed or has no flight
//! controller at all. The answer is sent before the Wi-Fi moves, since it
//! travels over the link that is about to drop: `moved` says the drone is on
//! its way. It returns to the radio it came from by itself when the new one has
//! not taken it within fifteen seconds
//! ([`FleetNetwork::move_to_pinned`]).
//!
//! Every refusal is `{"error": "<code>", "detail": "<why>"}`.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use ados_control_core::state::AppState;
use ados_net::managers::wifi_client::fleet::{is_bssid, FleetNetwork};
use ados_net::TokioCmdRunner;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

/// How long the answer has to leave before the link drops.
const ANSWER_GRACE: Duration = Duration::from_secs(1);

/// The saved networks, held for the length of one move.
static NETWORK: LazyLock<Arc<Mutex<FleetNetwork>>> =
    LazyLock::new(|| Arc::new(Mutex::new(FleetNetwork::new(Arc::new(TokioCmdRunner)))));

/// The `POST /network/fleet-ap` body.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FleetApRequest {
    /// The hotspot radio to move to.
    pub bssid: String,
}

/// `POST /network/fleet-ap`: the drone is on its way.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FleetApMoved {
    /// Always `true`.
    pub moved: bool,
}

pub(super) fn refuse(status: StatusCode, error: &str, detail: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": error, "detail": detail.into() })),
    )
        .into_response()
}

/// `POST /api/v1/network/fleet-ap`.
#[allow(clippy::result_large_err)]
pub async fn post_fleet_ap(
    State(state): State<AppState>,
    Json(body): Json<FleetApRequest>,
) -> Result<Json<FleetApMoved>, Response> {
    let joined = ados_protocol::fleet_join::membership().is_some();
    let may_move = ados_protocol::armed::link_may_drop(state.state.snapshot_at());
    start_move(&NETWORK, joined, may_move, &body.bssid).await
}

#[allow(clippy::result_large_err)]
async fn start_move(
    network: &Arc<Mutex<FleetNetwork>>,
    joined: bool,
    may_move: bool,
    bssid: &str,
) -> Result<Json<FleetApMoved>, Response> {
    if !is_bssid(bssid) {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            "E_BSSID_INVALID",
            "bssid must be six hex pairs separated by colons.",
        ));
    }
    if !joined {
        return Err(refuse(
            StatusCode::CONFLICT,
            "E_NOT_JOINED",
            "This drone did not join a ground station's hotspot.",
        ));
    }
    if !may_move {
        return Err(refuse(
            StatusCode::CONFLICT,
            "E_ARMED",
            "The drone is armed, or its armed state is not known. Its Wi-Fi stays where it is.",
        ));
    }
    let Ok(network) = Arc::clone(network).try_lock_owned() else {
        return Err(refuse(
            StatusCode::CONFLICT,
            "E_MOVE_BUSY",
            "The drone is already moving to another radio.",
        ));
    };
    let from = network.current_bssid().await;
    if let Err(e) = network.pin(bssid).await {
        tracing::warn!(error = %e, bssid, "fleet_ap_pin_failed");
        return Err(refuse(
            StatusCode::BAD_GATEWAY,
            "E_MOVE_FAILED",
            format!("The drone's Wi-Fi settings could not be changed: {e}"),
        ));
    }
    tracing::info!(?from, to = bssid, "fleet_ap_move");
    tokio::spawn(async move {
        tokio::time::sleep(ANSWER_GRACE).await;
        network.move_to_pinned(from.as_deref()).await;
    });
    Ok(Json(FleetApMoved { moved: true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_net::{CmdOut, CmdRunner};
    use async_trait::async_trait;

    const TO: &str = "02:00:00:00:00:0b";

    /// Records each command, and fails those holding `refuses`.
    struct Recorder {
        calls: std::sync::Mutex<Vec<String>>,
        refuses: &'static str,
    }

    #[async_trait]
    impl CmdRunner for Recorder {
        async fn run(&self, argv: &[&str], _timeout: Duration) -> CmdOut {
            let line = argv.join(" ");
            let rc = i32::from(!self.refuses.is_empty() && line.contains(self.refuses));
            self.calls.lock().unwrap().push(line);
            CmdOut {
                rc,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    }

    fn network(refuses: &'static str) -> (Arc<Recorder>, Arc<Mutex<FleetNetwork>>) {
        let calls = Arc::new(Recorder {
            calls: std::sync::Mutex::default(),
            refuses,
        });
        let runner: Arc<dyn CmdRunner> = calls.clone();
        (calls, Arc::new(Mutex::new(FleetNetwork::new(runner))))
    }

    async fn refusal(outcome: Result<Json<FleetApMoved>, Response>) -> (u16, String) {
        let response = outcome.unwrap_err();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body["detail"].is_string());
        (status, body["error"].as_str().unwrap().to_string())
    }

    #[tokio::test]
    async fn nothing_is_touched_when_the_move_is_refused() {
        let (nm, net) = network("");
        let refused = |joined, may_move, bssid: &'static str| {
            let net = Arc::clone(&net);
            async move { refusal(start_move(&net, joined, may_move, bssid).await).await }
        };
        assert_eq!(
            refused(true, true, "not-a-bssid").await,
            (400, "E_BSSID_INVALID".into())
        );
        assert_eq!(refused(false, true, TO).await, (409, "E_NOT_JOINED".into()));
        assert_eq!(refused(true, false, TO).await, (409, "E_ARMED".into()));
        assert!(nm.calls.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_answer_comes_before_the_link_moves_and_one_move_runs_at_a_time() {
        let (nm, net) = network("");
        assert!(start_move(&net, true, true, TO).await.is_ok());
        let ups = || {
            let calls = nm.calls.lock().unwrap();
            calls.iter().filter(|c| c.contains("connection up")).count()
        };
        assert_eq!(ups(), 0);
        assert_eq!(
            refusal(start_move(&net, true, true, TO).await).await,
            (409, "E_MOVE_BUSY".into())
        );
        tokio::time::sleep(ANSWER_GRACE * 2).await;
        assert_eq!(ups(), 1);
        assert!(start_move(&net, true, true, TO).await.is_ok(), "free again");
    }

    #[tokio::test]
    async fn a_radio_that_cannot_be_pinned_is_not_moved_to() {
        let (nm, net) = network("modify");
        assert_eq!(
            refusal(start_move(&net, true, true, TO).await).await,
            (502, "E_MOVE_FAILED".into())
        );
        assert!(!nm.calls.lock().unwrap().iter().any(|c| c.contains(" up ")));
    }
}
