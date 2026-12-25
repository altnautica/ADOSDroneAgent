//! Which frames the agent-held key signs on their way to the flight controller.

use ados_protocol::ipc::{InjectorClaim, IpcPeer};
use ados_protocol::mavlink::{Frames, IFLAG_SIGNED};
use ados_protocol::mavlink_signing::{signed_with, Key, NodeKeys, KEY_FILE};

use super::tests::CapturingWriter;
use super::*;
use crate::config::MavlinkConfig;
use crate::connection::Caller;
use crate::follow_beacon::LinkId;
use crate::param_cache::ParamCache;
use crate::signing::AgentSigning;
use crate::state::VehicleState;

const KEY: Key = [7; 32];

struct Link {
    fc: std::sync::Arc<FcConnection>,
    wire: std::sync::mpsc::Receiver<Vec<u8>>,
    _dir: tempfile::TempDir,
}

/// An open link of a node with agent signing on, holding `key`.
async fn link(key: Option<Key>) -> Link {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join(KEY_FILE);
    NodeKeys {
        current: key,
        pending: None,
    }
    .save(&key_path)
    .unwrap();
    let signing = AgentSigning::new(true, key_path, dir.path().join("ts"));
    signing.refresh(std::time::SystemTime::now());

    let mut fc = FcConnection::new(
        MavlinkConfig::default(),
        std::sync::Arc::new(tokio::sync::Mutex::new(VehicleState::default())),
        std::sync::Arc::new(tokio::sync::Mutex::new(ParamCache::new(
            dir.path().join("params.json"),
        ))),
    );
    std::sync::Arc::get_mut(&mut fc).unwrap().agent_signing = signing;
    let (tx, wire) = std::sync::mpsc::channel();
    fc.connected.store(true, Ordering::Relaxed);
    *fc.io.writer.lock().await = Some(Box::pin(CapturingWriter(tx)));
    Link {
        fc,
        wire,
        _dir: dir,
    }
}

impl Link {
    /// The frames written since the last call.
    fn frames(&self) -> Vec<Vec<u8>> {
        let bytes: Vec<u8> = self.wire.try_iter().flatten().collect();
        Frames::new(&bytes).map(<[u8]>::to_vec).collect()
    }

    /// Write `frame` as the MAVLink-socket client `peer` and return what
    /// reached the flight controller.
    async fn sent_by(&self, peer: &IpcPeer, frame: &[u8]) -> Vec<Vec<u8>> {
        let caller = Caller::of_ipc(peer);
        self.fc
            .send_client_bytes(frame, caller, peer.injector.as_ref())
            .await;
        self.frames()
    }
}

fn injector(client_id: &str) -> IpcPeer {
    IpcPeer {
        injector: Some(InjectorClaim {
            client_id: client_id.into(),
            ticket: None,
        }),
        ..IpcPeer::default()
    }
}

fn pilot() -> IpcPeer {
    injector(crate::pilot_link::PILOT_INJECTOR)
}

fn param_request(system_id: u8, component_id: u8) -> Vec<u8> {
    let header = MavHeader {
        system_id,
        component_id,
        sequence: 0,
    };
    let msg = MavMessage::PARAM_REQUEST_LIST(PARAM_REQUEST_LIST_DATA {
        target_system: 1,
        target_component: 1,
    });
    mavlink::serialize_v2(header, &msg).unwrap()
}

fn timestamp(frame: &[u8]) -> u64 {
    let at = frame.len() - 12;
    let mut b = [0u8; 8];
    b[..6].copy_from_slice(&frame[at..at + 6]);
    u64::from_le_bytes(b)
}

#[tokio::test]
async fn the_front_the_pilot_and_the_router_share_one_rising_clock() {
    let link = link(Some(KEY)).await;
    let front = IpcPeer::default();
    let mut sent = Vec::new();
    for _ in 0..3 {
        sent.extend(link.sent_by(&front, &param_request(255, 190)).await);
        sent.extend(link.sent_by(&pilot(), &param_request(1, 240)).await);
        link.fc.send_heartbeat().await;
        sent.extend(link.frames());
    }
    assert_eq!(sent.len(), 9);
    for frame in &sent {
        assert!(signed_with(frame, &KEY));
        assert!(mavlink::frame_checksum_ok(frame));
    }
    assert!(sent.windows(2).all(|w| timestamp(&w[0]) < timestamp(&w[1])));
}

#[tokio::test]
async fn a_frame_a_client_signed_is_untouched() {
    let link = link(Some(KEY)).await;
    let mut foreign = param_request(255, 190);
    foreign[2] |= IFLAG_SIGNED;
    foreign.extend([0x44; 13]);
    for peer in [IpcPeer::default(), pilot()] {
        assert_eq!(
            link.sent_by(&peer, &foreign).await,
            [foreign.clone()],
            "{peer:?}"
        );
    }
}

/// The key vouches for this node's own services, never for whoever else can
/// reach the router.
#[tokio::test]
async fn another_clients_unsigned_frame_stays_unsigned() {
    let link = link(Some(KEY)).await;
    let frame = param_request(255, 190);
    let forwarder = IpcPeer {
        off_box_source: true,
        ..IpcPeer::default()
    };
    let plugin_as_pilot = IpcPeer {
        plugin_relay: true,
        ..pilot()
    };
    for peer in [forwarder, plugin_as_pilot, injector("ai-mission")] {
        assert_eq!(
            link.sent_by(&peer, &frame).await,
            std::slice::from_ref(&frame),
            "{peer:?}"
        );
    }
    for origin in [
        ClientOrigin::Trusted,
        ClientOrigin::Relayed,
        ClientOrigin::Unauthenticated,
    ] {
        link.fc
            .send_client_bytes(&frame, (origin, LinkId::Ws(1)), None)
            .await;
        assert_eq!(link.frames(), std::slice::from_ref(&frame), "{origin:?}");
    }
}

#[tokio::test]
async fn a_node_without_a_key_sends_what_it_was_given() {
    let link = link(None).await;
    let frame = param_request(255, 190);
    for peer in [IpcPeer::default(), pilot()] {
        assert_eq!(
            link.sent_by(&peer, &frame).await,
            std::slice::from_ref(&frame)
        );
    }
    link.fc.send_heartbeat().await;
    assert_eq!(link.frames()[0][2], 0);
}

#[tokio::test]
async fn an_msp_flight_controller_gets_no_signed_frame_either() {
    let link = link(Some(KEY)).await;
    link.fc
        .identity
        .send_modify(|id| id.fc_variant = Some("betaflight".into()));
    let frame = param_request(255, 190);
    for peer in [IpcPeer::default(), pilot()] {
        assert!(link.sent_by(&peer, &frame).await.is_empty());
    }
    link.fc.send_heartbeat().await;
    assert!(link.wire.try_iter().next().is_none());
}

/// The node holds a key, but the flight controller was enrolled with another
/// one since: its commands are being dropped, and the status says so.
#[tokio::test]
async fn a_replaced_key_raises_the_unsigned_command_risk() {
    let link = link(Some(KEY)).await;
    link.fc
        .identity
        .send_modify(|id| id.fc_device = Some("/dev/ttyAMA0".into()));
    let other = self::link(Some([8; 32])).await;
    let written = |l: &Link| l.frames().remove(0);

    link.fc.send_heartbeat().await;
    link.fc.note_vehicle_frame(&written(&link));
    assert_eq!(link.fc.agent_commands_unsigned_rejected_risk(), Some(false));

    other.fc.send_heartbeat().await;
    link.fc.note_vehicle_frame(&written(&other));
    assert_eq!(link.fc.agent_commands_unsigned_rejected_risk(), Some(true));
}
