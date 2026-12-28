//! The ground half of the bind without a TUN device: the bind [`Session`]
//! (a userspace IPv4/TCP endpoint) carried over the engine `Tunnel` on the
//! radio driver, handing the drone its `drone.key`. Runs on any host the
//! radio driver runs on.
//!
//! Paired only with peer proof: data decoded on the bind receive plane during
//! this session, and the drone's `OK`.

use std::time::{Duration, Instant};

use ados_link_model::fleet_key::FleetKeypair;
use ados_radio_wire::RX_FLAG_CRC_OK;
use ados_wfb_engine::{generate_keys, OutFrame, RxMeta, AGG_TIMEOUT, TUN_MTU};

use super::exchange::Outcome;
use super::session::Session;
use super::{bundle, radio, GROUND};
use crate::backend::userspace::plane_proc::{chains, lost};

/// The agent's key-transfer budget.
pub const BIND_BUDGET: Duration = Duration::from_secs(90);

/// A bind the drone accepted.
#[derive(Debug)]
pub struct Bound {
    /// What the drone's bind server answered `VERSION` with.
    pub drone_version: String,
    /// The link keys; the drone now holds `keys.drone`.
    pub keys: FleetKeypair,
}

/// The verdict on a finished session.
pub fn verdict(outcome: Option<Outcome>, heard: bool) -> Result<String, String> {
    match outcome {
        Some(Outcome::Accepted(version)) if heard => Ok(version),
        Some(Outcome::Refused(reason)) => Err(format!("the drone refused the key: {reason}")),
        _ if !heard => Err("no drone answered on the bind channel".into()),
        Some(Outcome::Unexpected(step)) => {
            Err(format!("the drone stopped answering during {step}"))
        }
        _ => Err("the drone did not answer in time".into()),
    }
}

fn generated() -> Result<FleetKeypair, String> {
    let keys = generate_keys().map_err(|e| format!("key generation: {e}"))?;
    Ok(FleetKeypair {
        gs: keys.gs.to_bytes(),
        drone: keys.drone.to_bytes(),
    })
}

/// Run one ground bind on the configured adapter. The drone gets the drone
/// half of `held`, or of a generated pair when this ground holds none.
pub async fn run(held: Option<FleetKeypair>) -> Result<Bound, String> {
    let keys = match held {
        Some(keys) => keys,
        None => generated()?,
    };
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let bundle = bundle::encode(&keys.drone, now_s);
    let mut r = radio::open(GROUND, "wfb-bind-gs".into()).await?;
    let id = r.id;
    tracing::info!(channel = r.channel, "ground bind started");

    let start = Instant::now();
    let mut session = Session::new(bundle, TUN_MTU, start, start + BIND_BUDGET);
    let mut frames: Vec<OutFrame> = Vec::new();
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut tick = tokio::time::interval(AGG_TIMEOUT.min(Duration::from_millis(5)));
    let outcome = loop {
        tokio::select! {
            _ = tick.tick() => {}
            m = r.pushes.rx.recv() => {
                let Some(m) = m else { return Err("radio driver connection closed".into()) };
                if m.id == id && m.flags & RX_FLAG_CRC_OK != 0 {
                    let meta = RxMeta {
                        rssi_dbm: chains(&m.rssi_dbm, i8::MIN),
                        snr_db: chains(&m.snr_db, 0),
                        adapter: m.id,
                        tsf_us: m.tsf_us,
                    };
                    r.tunnel.on_frame(&m.mpdu, &meta, &mut packets);
                    session.dev.rx.extend(packets.drain(..));
                }
            }
            ev = r.pushes.events.recv() => match ev {
                Some(ev) if ev.id == id && lost(ev.kind) => {
                    return Err(format!("adapter {} lost ({:?})", ev.id, ev.kind));
                }
                Some(_) => {}
                None => return Err("radio driver connection closed".into()),
            },
        }
        let now = Instant::now();
        let done = session.step(now);
        while let Some(p) = session.dev.tx.pop_front() {
            r.tunnel.send(now, &p, &mut frames);
        }
        r.tunnel.tick(now, &mut frames);
        r.send(&mut frames);
        if let Some(outcome) = done {
            break outcome;
        }
    };
    let heard = r.tunnel.rx_stats().packets_received > 0;
    tracing::info!(?outcome, heard, "ground bind finished");
    verdict(outcome, heard).map(|drone_version| Bound {
        drone_version,
        keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_generated_pair_is_one_a_later_bind_can_hand_out() {
        let keys = generated().unwrap();
        assert_eq!(FleetKeypair::matched(&keys.gs, &keys.drone), Some(keys));
    }

    #[test]
    fn paired_only_with_frames_heard_and_the_drone_s_ok() {
        let ok = || Some(Outcome::Accepted("v".into()));
        assert_eq!(verdict(ok(), true), Ok("v".into()));
        assert!(verdict(ok(), false)
            .unwrap_err()
            .contains("no drone answered"));
        assert!(verdict(Some(Outcome::Refused("busy".into())), true)
            .unwrap_err()
            .contains("refused"));
        assert!(verdict(None, false)
            .unwrap_err()
            .contains("no drone answered"));
        assert!(verdict(Some(Outcome::Unexpected("BIND")), true)
            .unwrap_err()
            .contains("during BIND"));
    }
}
