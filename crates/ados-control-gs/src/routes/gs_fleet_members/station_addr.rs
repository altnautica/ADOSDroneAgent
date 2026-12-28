//! Telling a drone on the operator's router where this station is.
//!
//! A drone looks for its station at the address it joined it at. The router may
//! give this computer another one, and the drone would then not find it after its
//! next reconnect. While the drone still answers it is told the new address, over
//! the radio when it is there. It is told once when this station begins to follow
//! it, since the address may have changed while nothing ran here.

use std::net::Ipv4Addr;
use std::time::Duration;

use serde_json::json;

use super::lane::Lane;
use super::FleetControl;

/// The drone's route that takes the address.
const DRONE_STATION_PATH: &str = "/api/v1/network/fleet-station";
/// How long a drone may take over Wi-Fi; the radio relay has its own bound.
const TELL_TIMEOUT: Duration = Duration::from_secs(5);
/// The wait before a drone that did not take the address is told again.
const TELL_AGAIN: Duration = Duration::from_secs(10);
/// How often a drone that answers on no link is looked for.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// Keep `device_id` told of this station's address on the router, over whatever
/// `lane` is open. Never returns.
pub(super) async fn follow(
    device_id: &str,
    gs_device_id: &str,
    control: &FleetControl,
    lane: impl Fn(&FleetControl) -> Option<Lane>,
) {
    let mut station = control.router_addr();
    let mut told = None;
    // One warning per address.
    let mut refused = None;
    loop {
        let addr = *station.borrow_and_update();
        let wait = match addr.filter(|addr| told != Some(*addr)) {
            None => None,
            Some(addr) => match lane(control) {
                None => Some(LOOK_EVERY),
                Some(lane) => match tell(&lane, gs_device_id, addr).await {
                    Told::Taken => {
                        tracing::info!(device_id, %addr, "fleet_drone_told_station_address");
                        told = Some(addr);
                        None
                    }
                    Told::Refused(why) => {
                        if refused.replace(addr) != Some(addr) {
                            tracing::warn!(device_id, %addr, %why, "fleet_drone_refused_station_address");
                        }
                        Some(TELL_AGAIN)
                    }
                    Told::Silent(error) => {
                        tracing::debug!(device_id, %addr, %error, "fleet_drone_not_told_station_address");
                        Some(TELL_AGAIN)
                    }
                },
            },
        };
        // The sender is `control`'s own, so waiting for it cannot fail.
        let changed = station.changed();
        let _ = match wait {
            Some(wait) => tokio::time::timeout(wait, changed).await.unwrap_or(Ok(())),
            None => changed.await,
        };
    }
}

/// How a drone took the address.
enum Told {
    Taken,
    Refused(String),
    Silent(String),
}

async fn tell(lane: &Lane, gs_device_id: &str, addr: Ipv4Addr) -> Told {
    let body = json!({ "gs_addr": addr, "gs_device_id": gs_device_id });
    match lane.post(DRONE_STATION_PATH, &body, TELL_TIMEOUT).await {
        Ok(answer) if answer.ok() => Told::Taken,
        Ok(answer) => Told::Refused(answer.reason()),
        Err(error) => Told::Silent(error),
    }
}

#[cfg(test)]
#[path = "station_addr_tests.rs"]
mod tests;
