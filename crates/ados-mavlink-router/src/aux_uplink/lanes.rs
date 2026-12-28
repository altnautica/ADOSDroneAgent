//! The batches being filled, one per drone and uplink transmitter.
//!
//! A frame for one drone goes to the transmitter of the radio group that drone is
//! on. One for every drone goes to each group's.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::AtomicU64;

use ados_protocol::aux_mux::DroneAddress;
use ados_protocol::radio_groups::{Addressee, UplinkPorts};
use tokio::net::UdpSocket;
use tokio::time::Instant;

use super::{flush, pieces_to_send, room, urgent, BATCH_WINDOW};

#[derive(Default)]
struct Batch {
    bytes: Vec<u8>,
    /// When it goes out, full or not: set by the first frame in it and not
    /// moved by later ones, so a client that sends steadily faster than the
    /// window cannot hold it back.
    due: Option<Instant>,
}

/// Where a batch goes: a transmitter's loopback port, and the drone it is for or
/// every one.
type Lane = (u16, Option<DroneAddress>);

impl Batch {
    async fn send(&mut self, sock: &UdpSocket, (port, drone): Lane) {
        flush(sock, to(port), drone, &mut self.bytes).await;
        self.due = None;
    }

    async fn push(&mut self, sock: &UdpSocket, lane: Lane, piece: &[u8]) {
        if self.bytes.len() + piece.len() > room(lane.1) {
            self.send(sock, lane).await;
        }
        self.bytes.extend_from_slice(piece);
        self.due
            .get_or_insert_with(|| Instant::now() + BATCH_WINDOW);
    }
}

fn to(port: u16) -> SocketAddr {
    ([127, 0, 0, 1], port).into()
}

/// Every batch that is or was filled.
pub(super) struct Lanes {
    sock: UdpSocket,
    ports: UplinkPorts,
    batches: BTreeMap<Lane, Batch>,
}

impl Lanes {
    pub(super) fn new(sock: UdpSocket, ports: UplinkPorts) -> Self {
        Self {
            sock,
            ports,
            batches: BTreeMap::new(),
        }
    }

    /// Put `chunk`, which is for `drone` or for every one, where it belongs, and
    /// send at once what holds a stick or a command.
    pub(super) async fn push(
        &mut self,
        drone: Option<DroneAddress>,
        chunk: &[u8],
        partial_dropped: &AtomicU64,
    ) {
        if chunk.is_empty() {
            return;
        }
        let ports = self.ports.aux(match drone {
            Some(drone) => Addressee::Slot(drone.slot),
            None => Addressee::Fleet,
        });
        let pieces = pieces_to_send(chunk, room(drone), partial_dropped);
        // Sticks and commands never wait out the window.
        let now = urgent(chunk);
        for port in ports.iter().copied() {
            let lane = (port, drone);
            let batch = self.batches.entry(lane).or_default();
            for piece in &pieces {
                batch.push(&self.sock, lane, piece).await;
            }
            if now {
                batch.send(&self.sock, lane).await;
            }
        }
    }

    /// When the first batch is due; `None` with nothing waiting.
    pub(super) fn due(&self) -> Option<Instant> {
        self.batches.values().filter_map(|b| b.due).min()
    }

    /// Send every batch due by `now`.
    pub(super) async fn send_due(&mut self, now: Instant) {
        for (lane, batch) in &mut self.batches {
            if batch.due.is_some_and(|due| due <= now) {
                batch.send(&self.sock, *lane).await;
            }
        }
    }

    /// Send everything that waits.
    pub(super) async fn send_all(&mut self) {
        for (lane, batch) in &mut self.batches {
            batch.send(&self.sock, *lane).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ados_protocol::aux_mux;
    use ados_protocol::radio_groups::{GroupDrone, RadioGroupStatus, RadioGroupsDoc};
    use std::time::Duration;

    /// The next datagram: the drone it is for, or every one, and its frames.
    async fn got(on: &UdpSocket) -> Option<(Option<DroneAddress>, Vec<u8>)> {
        let mut buf = [0u8; 2048];
        let (n, _) = tokio::time::timeout(Duration::from_millis(200), on.recv_from(&mut buf))
            .await
            .ok()?
            .unwrap();
        let (_, payload) = aux_mux::decode(&buf[..n]).unwrap();
        Some(match aux_mux::from_drone_payload(payload) {
            Some((drone, _, frames)) => (Some(drone), frames.to_vec()),
            None => (None, payload.to_vec()),
        })
    }

    /// COMMAND_LONG to system `target`.
    fn command(target: u8) -> Vec<u8> {
        let mut payload = [0u8; 33];
        payload[30] = target;
        let mut f = vec![0xfd, 33, 0, 0, 0, 255, 190, 76, 0, 0];
        f.extend_from_slice(&payload);
        f.extend_from_slice(&[0, 0]);
        f
    }

    fn heartbeat() -> Vec<u8> {
        let mut f = vec![0xfd, 9, 0, 0, 0, 255, 190, 0, 0, 0];
        f.extend_from_slice(&[0; 11]);
        f
    }

    #[tokio::test]
    async fn a_frame_goes_only_to_the_group_its_drone_is_on() {
        let (one, two) = (
            UdpSocket::bind("127.0.0.1:0").await.unwrap(),
            UdpSocket::bind("127.0.0.1:0").await.unwrap(),
        );
        let group = |id: &str, on: &UdpSocket, slot: u8| RadioGroupStatus {
            id: id.into(),
            aux_port: on.local_addr().unwrap().port(),
            drones: vec![GroupDrone {
                slot,
                device_id: format!("drone-{slot:04}"),
                mcs: None,
            }],
            ..Default::default()
        };
        let ports = UplinkPorts::live(5810, one.local_addr().unwrap().port());
        ports.publish(RadioGroupsDoc {
            groups: vec![group("g1", &one, 1), group("g2", &two, 2)],
            ..Default::default()
        });
        let mut lanes = Lanes::new(UdpSocket::bind("127.0.0.1:0").await.unwrap(), ports);
        let dropped = AtomicU64::new(0);
        let drone = |slot: u8| Some(DroneAddress::new(slot, &format!("drone-{slot:04}")));

        // Both drones use system id 1.
        lanes.push(drone(2), &command(1), &dropped).await;
        assert_eq!(got(&two).await, Some((drone(2), command(1))));
        assert_eq!(got(&one).await, None);

        lanes.push(None, &command(0), &dropped).await;
        for on in [&one, &two] {
            assert_eq!(got(on).await, Some((None, command(0))));
        }

        // What waits for one drone does not go out as another's.
        lanes.push(drone(1), &heartbeat(), &dropped).await;
        lanes.push(None, &heartbeat(), &dropped).await;
        lanes.push(drone(1), &command(1), &dropped).await;
        let both = [heartbeat(), command(1)].concat();
        assert_eq!(got(&one).await, Some((drone(1), both)));
        lanes.send_all().await;
        assert_eq!(got(&one).await, Some((None, heartbeat())));
        assert_eq!(lanes.due(), None);
    }

    #[tokio::test]
    async fn an_addressed_batch_leaves_room_for_its_address() {
        let on = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let ports = UplinkPorts::live(5810, on.local_addr().unwrap().port());
        let mut lanes = Lanes::new(UdpSocket::bind("127.0.0.1:0").await.unwrap(), ports);
        let to = Some(DroneAddress::new(1, "drone-0001"));
        let dropped = AtomicU64::new(0);
        // Fifty would fill a datagram past what the address leaves.
        let mut sent = 0;
        while sent < 2 * aux_mux::AUX_MAX_PAYLOAD {
            lanes.push(to, &heartbeat(), &dropped).await;
            sent += heartbeat().len();
        }
        lanes.send_all().await;
        let mut arrived = 0;
        while let Some((drone, frames)) = got(&on).await {
            assert_eq!(drone, to);
            arrived += frames.len();
        }
        assert_eq!(arrived, sent);
    }
}
