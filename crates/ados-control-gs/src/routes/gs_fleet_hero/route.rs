//! `POST /api/v1/ground-station/fleet/hero`: select the hero drone.

use super::*;

/// `POST /api/v1/ground-station/fleet/hero` — select the fleet's hero drone.
pub async fn post_fleet_hero(
    State(state): State<AppState>,
    body: Option<Json<Value>>,
) -> Result<(StatusCode, Json<HeroSelection>), Response> {
    let body = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let Some(device_id) = body
        .get("device_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(detail(StatusCode::BAD_REQUEST, "device_id is required"));
    };

    let Some(proxy) = state.aux_rpc_proxy.clone() else {
        return Err(detail(
            StatusCode::SERVICE_UNAVAILABLE,
            "relay-proxy not initialised on this node",
        ));
    };

    let slots = registered_slots();

    // An unregistered target is refused BEFORE a single call goes out: an
    // operator typo must never demote the fleet to chase a drone that is not
    // there.
    let Some(plan) = plan_hero(&slots, device_id) else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({
                "detail": {"error": {"code": "E_UNKNOWN_DEVICE", "device_id": device_id}}
            })),
        )
            .into_response());
    };

    // The selection runs on its own task and this handler only awaits its
    // handle: a client that times out, or a connection that drops mid-request,
    // no longer aborts the calls in flight or skips recording and publishing
    // the hero.
    let caller = profile_caller(proxy, Arc::from(slots.as_slice()));
    let selected = select_hero(
        fleet_hero_state(),
        slots,
        plan,
        device_id.to_string(),
        caller,
        hero_sidecar(),
    )
    .await;
    let report = match selected {
        Ok(report) => report,
        Err(e) => {
            tracing::error!(error = %e, device_id = %device_id, "fleet_hero_selection_task_failed");
            return Err(detail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "hero selection task failed",
            ));
        }
    };

    Ok((
        outcome_status(&report),
        Json(outcome_body(device_id, &report)),
    ))
}

/// `200` when every registered drone confirmed; `502 Bad Gateway` when the
/// hero's OWN promotion failed, because the drone the operator picked is still
/// a thumbnail; `207 Multi-Status` when only demotions failed or have not
/// answered yet. Each carries the same per-slot body.
pub(super) fn outcome_status(report: &SelectionReport) -> StatusCode {
    if report.hero_failed() {
        StatusCode::BAD_GATEWAY
    } else if report.complete() {
        StatusCode::OK
    } else {
        StatusCode::MULTI_STATUS
    }
}

/// `POST /fleet/hero`: the selected hero and one row per registered slot, in
/// slot order. The status is 200 when every drone confirmed, 502 when the
/// hero's own promotion failed, 207 when only demotions failed or are pending.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct HeroSelection {
    pub hero: String,
    pub slots: Vec<HeroSlot>,
}

/// One slot's outcome. A `pending` row is a drone still being called when the
/// report was cut; it is neither a success nor a failure yet.
#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct HeroSlot {
    pub device_id: String,
    pub error: Option<String>,
    pub ok: bool,
    pub pending: bool,
    /// The video profile the slot was asked for.
    pub profile: &'static str,
    pub slot: u8,
}

/// The response body: the selected hero plus one row per registered slot, in
/// slot order.
pub(super) fn outcome_body(hero: &str, report: &SelectionReport) -> HeroSelection {
    let resolved = report.resolved.iter().map(|o| HeroSlot {
        device_id: o.device_id.clone(),
        error: o.error.clone(),
        ok: o.ok,
        pending: false,
        profile: o.profile.as_str(),
        slot: o.slot,
    });
    let pending = report.pending.iter().map(|t| HeroSlot {
        device_id: t.device_id.clone(),
        error: None,
        ok: false,
        pending: true,
        profile: t.profile.as_str(),
        slot: t.slot,
    });
    let mut slots: Vec<HeroSlot> = resolved.chain(pending).collect();
    slots.sort_by_key(|row| row.slot);
    HeroSelection {
        hero: hero.to_owned(),
        slots,
    }
}
