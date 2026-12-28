//! Watching a drone at full quality.
//!
//! A viewer takes a lease with `POST /fleet/focus` and renews it while it
//! watches. A refusal is a 200 with `granted: false` and the reason in words;
//! the table of who watches what, and why a renewal can be refused, is
//! [`table`].
//!
//! A drone the long-range radio carries can be focused while its channel has the
//! room for full quality beside what the other drones send there. One that comes
//! to the radio while it is watched keeps its focus, and gets full quality there
//! once there is room; the answer's `tier` says what it sends.

use std::time::{Duration, Instant};

use ados_control_core::routes::detail;
use ados_link_model::airtime::NO_CAPACITY;
use ados_link_model::encoder::{
    check_lease_holder, lease_seconds_in_range, VideoTier, LEASE_MAX_S, LEASE_MIN_S,
};
use ados_link_model::fleet_members::{Bearer, FleetMember};
use axum::extract::Query;
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::gs_fleet_members::{fleet_control, member_view, FleetControl};
use super::wire::Reply;

mod table;
pub use table::{FocusTable, Grant};

/// The `POST /fleet/focus` body.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct FocusRequest {
    pub device_id: String,
    /// Who is watching: 1-64 characters of `[A-Za-z0-9._:-]`.
    pub holder: String,
    /// How long the focus lasts without a renewal, 5-120.
    pub ttl_s: u64,
}

/// `POST /fleet/focus` answer. Fields in sorted wire order.
#[derive(Debug, PartialEq, Serialize, schemars::JsonSchema)]
pub struct FocusResult {
    pub device_id: String,
    pub granted: bool,
    /// Why it was refused, in words for the operator.
    pub reason: Option<String>,
    /// The drones that lost focus to make room.
    pub released: Vec<String>,
    /// What the drone streams now.
    pub tier: VideoTier,
}

/// `POST /api/v1/ground-station/fleet/focus`.
pub async fn post_focus(Json(body): Json<FocusRequest>) -> Reply<FocusResult> {
    check_lease_holder(&body.holder).map_err(|e| detail(StatusCode::BAD_REQUEST, e))?;
    if !lease_seconds_in_range(body.ttl_s) {
        return Err(detail(
            StatusCode::BAD_REQUEST,
            format!("ttl_s must be between {LEASE_MIN_S} and {LEASE_MAX_S}"),
        ));
    }
    let member = member_view(&body.device_id);
    Ok(Json(focus(&fleet_control(), member, &body, Instant::now())))
}

fn focus(
    control: &FleetControl,
    member: Option<FleetMember>,
    body: &FocusRequest,
    now: Instant,
) -> FocusResult {
    let refused = |tier, reason: &str| FocusResult {
        device_id: body.device_id.clone(),
        granted: false,
        reason: Some(reason.to_string()),
        released: Vec::new(),
        tier,
    };
    let Some(member) = member else {
        return refused(
            VideoTier::default(),
            "This drone is not part of this ground station's fleet.",
        );
    };
    // A viewer keeps its place through a change or a short loss of the link.
    match member.bearer {
        Bearer::None if !member.focus => {
            return refused(member.tier, "This drone is not reachable right now.");
        }
        Bearer::Rtl if !member.focus && !control.radio_room(&body.device_id) => {
            return refused(member.tier, NO_CAPACITY);
        }
        _ => {}
    }
    let ttl = Duration::from_secs(body.ttl_s);
    let grant =
        control
            .focus
            .lock()
            .acquire(&body.device_id, &body.holder, ttl, control.max_focus(), now);
    match grant {
        Grant::Granted { released } => {
            let mut tier = VideoTier::Main;
            if control.refuses_writes(&body.device_id) {
                // With one encoder it plays what it sends by itself.
                let sends = control.http.sends(&body.device_id);
                tier = sends.filter(|s| !s.dual).map_or(tier, |s| s.tier);
            }
            if member.bearer == Bearer::Rtl {
                control.plan_radio();
                tier = control.radio_tier(&body.device_id).unwrap_or(member.tier);
            }
            FocusResult {
                device_id: body.device_id.clone(),
                granted: true,
                reason: None,
                released,
                tier,
            }
        }
        Grant::Displaced => refused(
            member.tier,
            "Another drone took this focus. Focus this drone again to take it back.",
        ),
    }
}

/// The `DELETE /fleet/focus` query.
#[derive(Debug, Deserialize)]
pub struct ReleaseQuery {
    pub device_id: String,
    pub holder: String,
}

/// `DELETE /fleet/focus` answer.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct FocusReleased {
    /// Whether this holder had the drone in focus.
    pub released: bool,
}

/// `DELETE /api/v1/ground-station/fleet/focus?device_id=&holder=`.
pub async fn delete_focus(Query(query): Query<ReleaseQuery>) -> Json<FocusReleased> {
    let control = fleet_control();
    let released = {
        let mut focus = control.focus.lock();
        focus.release(&query.device_id, &query.holder, Instant::now())
    };
    // Its room on the radio is free for the next request at once.
    control.plan_radio();
    Json(FocusReleased { released })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::gs_fleet_members::tests::{carried_by_radio, member_on};

    fn ask(control: &FleetControl, id: &str, bearer: Bearer) -> FocusResult {
        let body = FocusRequest {
            device_id: id.into(),
            holder: "wall".into(),
            ttl_s: 30,
        };
        focus(control, Some(member_on(id, bearer)), &body, Instant::now())
    }

    #[test]
    fn the_shipped_limit_is_four_and_the_fifth_releases_the_first() {
        let control = FleetControl::default();
        for n in 1..=4 {
            let got = ask(&control, &format!("drone-000{n}"), Bearer::Wifi);
            assert!(got.granted && got.released.is_empty());
        }
        let fifth = ask(&control, "drone-0005", Bearer::Wifi);
        assert_eq!(fifth.released, ["drone-0001"]);
        assert_eq!(fifth.tier, VideoTier::Main);
        let renewal = ask(&control, "drone-0001", Bearer::Wifi);
        assert!(!renewal.granted && renewal.reason.is_some());
    }

    #[test]
    fn a_radio_drone_is_focused_only_while_its_channel_has_the_room() {
        let control = FleetControl::default();
        // Six drones at the lowest rate fill the channel at `low`.
        carried_by_radio(&control, 6, 1);
        let refused = ask(&control, "drone-0001", Bearer::Rtl);
        assert!(!refused.granted);
        assert_eq!(refused.reason.as_deref(), Some("Not enough radio capacity"));
        assert!(control.focus.lock().focused(Instant::now()).is_empty());

        // At twice the rate one fits, and the others keep their pictures.
        carried_by_radio(&control, 6, 3);
        let got = ask(&control, "drone-0001", Bearer::Rtl);
        assert_eq!((got.granted, got.tier), (true, VideoTier::Main));
        assert_eq!(control.radio_tier("drone-0002"), Some(VideoTier::Low));
        assert!(ask(&control, "drone-0002", Bearer::Rtl).granted);
        assert!(!ask(&control, "drone-0003", Bearer::Rtl).granted);

        // Watched while it comes to a radio with no room: it stays watched, and
        // the answer says what it sends.
        carried_by_radio(&control, 6, 1);
        let member = FleetMember {
            focus: true,
            ..member_on("drone-0005", Bearer::Rtl)
        };
        let body = FocusRequest {
            device_id: "drone-0005".into(),
            holder: "wall".into(),
            ttl_s: 30,
        };
        let kept = focus(&control, Some(member), &body, Instant::now());
        assert!(kept.granted && kept.tier < VideoTier::Main, "{kept:?}");
    }

    #[test]
    fn a_drone_out_of_reach_or_out_of_the_fleet_takes_no_place() {
        let control = FleetControl::default();
        assert!(!ask(&control, "drone-0001", Bearer::None).granted);
        let body = FocusRequest {
            device_id: "drone-0009".into(),
            holder: "wall".into(),
            ttl_s: 30,
        };
        assert!(!focus(&control, None, &body, Instant::now()).granted);
        assert!(control.focus.lock().focused(Instant::now()).is_empty());
    }
}
