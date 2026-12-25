//! A flight controller that speaks MSP gets no MAVLink byte from any path, and
//! its silent link does not trip the TX watchdog.

use ados_protocol::ipc::InjectorClaim;
use ados_protocol::mavlink::ardupilotmega::{
    GPS_RTCM_DATA_DATA, SET_POSITION_TARGET_GLOBAL_INT_DATA,
};

use super::tests::CapturingWriter;
use super::*;
use crate::config::MavlinkConfig;
use crate::param_cache::ParamCache;
use crate::state::VehicleState;

type Wire = std::sync::mpsc::Receiver<Vec<u8>>;

/// An open drone link with every request lane due: an ArduPilot was latched on
/// this process earlier, so nothing but the MSP check holds the router back.
async fn link() -> (std::sync::Arc<FcConnection>, Wire) {
    let state = std::sync::Arc::new(tokio::sync::Mutex::new(VehicleState::default()));
    {
        let mut s = state.lock().await;
        s.autopilot = MavAutopilot::MAV_AUTOPILOT_ARDUPILOTMEGA as i64;
        s.last_heartbeat = "2026-01-01T00:00:00Z".into();
    }
    let params = std::sync::Arc::new(tokio::sync::Mutex::new(ParamCache::new(
        "/tmp/ados-msp-link-params.json",
    )));
    let conn = FcConnection::new(MavlinkConfig::default(), state, params);
    conn.latch_fc_identity(1, 1);
    let (tx, rx) = std::sync::mpsc::channel();
    conn.connected.store(true, Ordering::Relaxed);
    *conn.io.writer.lock().await = Some(Box::pin(CapturingWriter(tx)));
    (conn, rx)
}

/// [`link`] to a board its USB descriptor names, or to one that was only heard
/// sending MSP.
async fn msp_link(named: bool) -> (std::sync::Arc<FcConnection>, Wire) {
    let (conn, rx) = link().await;
    if named {
        conn.identity
            .send_modify(|id| id.fc_variant = Some("betaflight".into()));
    } else {
        conn.liveness.note_msp(Instant::now());
    }
    (conn, rx)
}

fn written(rx: &Wire) -> Vec<u8> {
    rx.try_iter().flatten().collect()
}

fn setpoint() -> MavMessage {
    MavMessage::SET_POSITION_TARGET_GLOBAL_INT(SET_POSITION_TARGET_GLOBAL_INT_DATA::default())
}

fn client_frame() -> Vec<u8> {
    let header = MavHeader {
        system_id: 255,
        component_id: 190,
        // A sequence byte of `#`, the character that opens the console.
        sequence: b'#',
    };
    mavlink::serialize_v2(header, &setpoint()).unwrap()
}

#[tokio::test]
async fn no_mavlink_byte_reaches_an_msp_flight_controller() {
    for named in [true, false] {
        let (conn, rx) = msp_link(named).await;

        // The router's own: heartbeat, every request lane, the pilot-death
        // mode, a swarm setpoint, the clock exchange, corrections.
        conn.send_heartbeat().await;
        for _ in 0..8 {
            conn.request_tick().await;
        }
        assert!(!conn.param_priming(), "no parameter download is started");
        assert!(!conn.send_set_mode(6).await);
        assert!(!conn.send_own(&setpoint()).await);
        assert!(!conn.send_timesync(1).await);
        conn.send_rtcm_fragment(GPS_RTCM_DATA_DATA::default()).await;
        assert!(written(&rx).is_empty(), "named={named}: own traffic");

        // Clients: the control plane, the pilot, a relayed operator, the raw
        // MSP socket, and a frame cut across two writes.
        let frame = client_frame();
        let pilot = InjectorClaim {
            client_id: crate::pilot_link::PILOT_INJECTOR.into(),
            ticket: None,
        };
        let local = ClientOrigin::Trusted;
        conn.send_client_bytes(&frame, local, None).await;
        conn.send_client_bytes(&frame, local, Some(&pilot)).await;
        let budget = Duration::from_millis(500);
        conn.send_client_bytes_bounded(&frame, ClientOrigin::Relayed, None, budget)
            .await;
        assert!(!conn.send_client_raw(&frame, local, None).await);
        conn.send_client_raw(&frame[..13], local, None).await;
        conn.send_client_raw(&frame[13..], local, None).await;
        assert!(written(&rx).is_empty(), "named={named}: client traffic");

        // MSP still goes through as sent.
        let msp = b"$M<\x00\x65\x65".to_vec();
        assert!(conn.send_client_bytes(&msp, local, None).await);
        assert_eq!(written(&rx), msp, "named={named}");
    }
}

#[tokio::test]
async fn a_mavlink_heartbeat_ends_the_msp_suspicion() {
    let (conn, rx) = msp_link(false).await;
    conn.send_heartbeat().await;
    assert!(written(&rx).is_empty());
    conn.liveness.note_heartbeat(Instant::now());
    conn.send_heartbeat().await;
    assert!(!written(&rx).is_empty());
}

#[tokio::test]
async fn the_tx_watchdog_trips_on_a_silent_mavlink_link_and_not_on_msp() {
    let stalled = |conn: &FcConnection| {
        conn.io.tx_liveness.lock().unwrap().last_progress_at = Instant::now() - FC_TX_STALL;
    };
    for named in [true, false] {
        let (conn, _rx) = msp_link(named).await;
        stalled(&conn);
        conn.tick_tx_watchdog().await;
        assert!(conn.io.writer.lock().await.is_some(), "named={named}");
    }
    let (conn, _rx) = link().await;
    stalled(&conn);
    conn.tick_tx_watchdog().await;
    assert!(conn.io.writer.lock().await.is_none());
}
