//! The lease that makes a drone's detector run. A drone detects on a camera
//! only while somebody holds one, so a station that stops renewing costs the
//! drone nothing for long.

use std::time::Duration;

use ados_protocol::detections_radio::GROUND_RADIO_OWNER;
use serde_json::{json, Value};

use crate::routes::gs_fleet_members::lane::Lane;

/// The lease of a station that reads the drone's own detection stream.
const HOTSPOT_OWNER: &str = "fleet-gs";

const DEMAND_PATH: &str = "/api/vision/demand";
const STATUS_PATH: &str = "/api/vision/status";
/// The camera a drone streams.
const PRIMARY_CAMERA: &str = "main";
const CALL_TIMEOUT: Duration = Duration::from_secs(3);

/// How long each lease lasts and how often it is renewed, in seconds. Over the
/// radio it is the longest a drone grants, renewed at half that, because every
/// renewal costs airtime.
#[derive(Debug, Clone, Copy)]
struct Terms {
    owner: &'static str,
    hold_s: u64,
    renew: Duration,
}

const HOTSPOT_TERMS: Terms = Terms {
    owner: HOTSPOT_OWNER,
    hold_s: 30,
    renew: Duration::from_secs(10),
};
const RADIO_TERMS: Terms = Terms {
    owner: GROUND_RADIO_OWNER,
    hold_s: 60,
    renew: Duration::from_secs(30),
};
/// The wait after a renewal the drone did not take.
const RETRY: Duration = Duration::from_secs(5);

/// One drone's lease, on every camera whose boxes are wanted.
pub struct DetectionLease {
    lane: Lane,
    terms: Terms,
    cameras: Vec<String>,
    held: bool,
}

impl DetectionLease {
    /// The lease the link behind `lane` takes; nothing is asked yet.
    pub fn over(lane: Lane) -> Self {
        let terms = match lane {
            Lane::Lan(..) => HOTSPOT_TERMS,
            Lane::Radio(..) => RADIO_TERMS,
        };
        Self {
            lane,
            terms,
            cameras: vec![PRIMARY_CAMERA.to_string()],
            held: false,
        }
    }

    /// Take the lease and keep renewing it. Never returns.
    pub async fn keep(&mut self) {
        loop {
            // Set first: an answer that was lost may still have granted it.
            self.held = true;
            let taken = self.hold(self.pace().hold_s).await;
            let wait = if taken { self.pace().renew } else { RETRY };
            tokio::time::sleep(wait).await;
        }
    }

    /// How long and how often. The leases of a hotspot drone that signs its
    /// writes go over the radio.
    fn pace(&self) -> Terms {
        if self.lane.writes_by_radio() {
            RADIO_TERMS
        } else {
            self.terms
        }
    }

    /// Give the lease back, if it was ever asked for.
    pub async fn release(&mut self) {
        if std::mem::take(&mut self.held) {
            for camera in &self.cameras {
                let _ = demand(&self.lane, camera, self.terms.owner, 0).await;
            }
        }
    }

    /// Hold every camera for `hold_s` seconds; whether all were granted.
    async fn hold(&mut self, hold_s: u64) -> bool {
        let mut granted = 0;
        for camera in &self.cameras {
            match demand(&self.lane, camera, self.terms.owner, hold_s).await {
                Ok(true) => granted += 1,
                Ok(false) => break,
                Err(()) => return false,
            }
        }
        if granted == self.cameras.len() {
            return true;
        }
        // The engine runs its cameras under names of their own.
        let Some(cameras) = cameras(&self.lane).await else {
            return false;
        };
        self.cameras = cameras;
        for camera in &self.cameras {
            if demand(&self.lane, camera, self.terms.owner, hold_s).await != Ok(true) {
                return false;
            }
        }
        true
    }
}

/// Take back the lease that has a drone send its boxes over the radio, now that
/// its own stream is open.
pub async fn end_radio_boxes(lane: &Lane) {
    let _ = demand(lane, PRIMARY_CAMERA, GROUND_RADIO_OWNER, 0).await;
}

/// Set one camera's lease. `Ok(false)` when the drone does not run that camera,
/// `Err` when it did not answer or cannot detect at all.
async fn demand(lane: &Lane, camera: &str, owner: &str, hold_s: u64) -> Result<bool, ()> {
    let body = json!({"camera_id": camera, "hold_s": hold_s, "owner": owner});
    match lane.post(DEMAND_PATH, &body, CALL_TIMEOUT).await {
        Ok(answer) if answer.ok() => Ok(true),
        Ok(answer) if answer.status == 400 => Ok(false),
        _ => Err(()),
    }
}

/// The cameras the drone's engine runs; `None` when it names none.
async fn cameras(lane: &Lane) -> Option<Vec<String>> {
    let answer = lane.get(STATUS_PATH, CALL_TIMEOUT).await.ok()?;
    let cameras = answer.body.pointer("/detection/cameras")?;
    let names: Vec<String> = cameras
        .as_object()
        .map(|map: &serde_json::Map<String, Value>| map.keys().cloned().collect())?;
    (!names.is_empty()).then_some(names)
}
