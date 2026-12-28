//! Commands and heartbeats while a drone changes link.

use ados_link_model::fleet_members::{FleetMembers, MemberVideo};
use ados_protocol::mavlink::{parse_any, sys_comp};
use bytes::Bytes;
use futures_util::FutureExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::watch;

use super::*;

/// Command `n` for system `target`, told apart from the others by its number.
fn command(target_system: u8, n: u16) -> Vec<u8> {
    let data = COMMAND_LONG_DATA {
        target_system,
        target_component: 1,
        command: MavCmd::MAV_CMD_DO_SET_MODE,
        param7: f32::from(n),
        ..Default::default()
    };
    frame(255, n as u8, &MavMessage::COMMAND_LONG(data))
}

/// The numbers of the commands in `bytes`.
fn numbers(bytes: &[u8]) -> Vec<u16> {
    Frames::new(bytes)
        .filter_map(|f| match parse_any(f) {
            Ok((_, MavMessage::COMMAND_LONG(c))) => Some(c.param7 as u16),
            _ => None,
        })
        .collect()
}

/// Everything `route` left for the radio.
fn on_the_radio(air: OnAir) -> Vec<u8> {
    air.into_iter().flat_map(|(_, frames)| frames).collect()
}

fn heartbeats(bytes: &[u8]) -> usize {
    Frames::new(bytes)
        .filter(|f| sys_comp(f) == Some((255, 1)) && ados_protocol::mavlink::msg_id(f) == Some(0))
        .count()
}

/// The fleet table with drone 1 on `bearer`.
fn table(bearer: Carrier) -> FleetMembers {
    let member = serde_json::json!({
        "ap_id": null, "armed": null, "battery_pct": null, "bearer": bearer, "detections_hz": null,
        "device_id": "drone-0001", "focus": false, "group": null, "last_seen_ms": null,
        "link_note": null, "moving": false, "name": "", "retry_pct": null, "rx_mbps": null,
        "signal_dbm": null, "slot": 1, "system_id": 1, "system_id_conflict": false,
        "tier": "grid", "tier_pinned": false, "via_router": false, "video": MemberVideo::default(),
    });
    FleetMembers {
        members: vec![serde_json::from_value(member).unwrap()],
        ..Default::default()
    }
}

/// A station with drone 1 on both links, no sockets and a clock the test moves:
/// the test plays the drone and both links.
struct Flight {
    lan: FleetLan,
    link: Arc<Link>,
    ground: Arc<Ground>,
    /// Something comes from the drone over Wi-Fi, over the radio.
    wifi: bool,
    radio: bool,
    sequence: u8,
    next: u16,
    ms: u64,
    /// What reached the drone over each link: the time and the number.
    by_wifi: Vec<(u64, u16)>,
    by_radio: Vec<(u64, u16)>,
    /// The operator's heartbeats that reached it over Wi-Fi and the radio.
    beats: (usize, usize),
}

impl Flight {
    async fn new() -> Self {
        let ground = ground();
        let lan = FleetLan::new(ground.dedupe.clone());
        let endpoint = Endpoint {
            mavlink: SocketAddr::from(([127, 0, 0, 1], 9)),
            api_key: "k1".into(),
        };
        let link = Arc::new(Link::new(1, endpoint));
        link.set_connected_for_test(true);
        let attached = Attached {
            link: link.clone(),
            task: tokio::spawn(std::future::pending()),
        };
        add(&lan, 1, Some(attached));
        lan.set_table(Some(&table(Carrier::Wifi)));
        Self {
            lan,
            link,
            ground,
            wifi: true,
            radio: true,
            sequence: 0,
            next: 0,
            ms: 0,
            by_wifi: Vec::new(),
            by_radio: Vec::new(),
            beats: (0, 0),
        }
    }

    /// `ms` milliseconds in steps of 100, each with one telemetry frame, one
    /// command and one operator heartbeat.
    async fn run(&mut self, ms: u64) {
        for _ in 0..ms / 100 {
            self.sequence = self.sequence.wrapping_add(1);
            let telemetry = Bytes::from(vehicle_heartbeat(1, self.sequence));
            if self.wifi {
                self.link.message_for_test(&self.ground, &telemetry);
            }
            if self.radio {
                let now = tokio::time::Instant::now().into_std();
                locked(&self.ground.dedupe).is_duplicate(1, Bearer::Radio, &telemetry, now);
            }
            self.lan.settle();
            let mut chunk = command(1, self.next);
            chunk.extend(gcs_heartbeat());
            self.next += 1;
            let on_air = on_the_radio(self.lan.route(None, chunk));
            self.beats.1 += heartbeats(&on_air);
            let at = self.ms;
            self.by_radio
                .extend(numbers(&on_air).into_iter().map(|n| (at, n)));
            if self.link.writable().is_ok() {
                if let Some(sent) = self.link.queue.next().now_or_never() {
                    self.beats.0 += heartbeats(&sent);
                    // Written to a dead link: it reaches nobody.
                    if self.wifi {
                        self.by_wifi
                            .extend(numbers(&sent).into_iter().map(|n| (at, n)));
                    }
                }
            }
            tokio::time::advance(Duration::from_millis(100)).await;
            self.ms += 100;
        }
    }

    fn carrier(&self) -> Value {
        self.lan.status()["links"][0]["carrier"].clone()
    }

    /// The commands that reached the drone over neither link. Fails when one
    /// reached it twice or a link carried them out of order.
    fn missing(&self) -> Vec<u16> {
        let mut got = BTreeSet::new();
        for (_, n) in self.by_wifi.iter().chain(&self.by_radio) {
            assert!(got.insert(*n), "command {n} went out twice");
        }
        for sent in [&self.by_wifi, &self.by_radio] {
            assert!(sent.is_sorted_by(|a, b| a.1 < b.1), "{sent:?}");
        }
        (0..self.next).filter(|n| !got.contains(n)).collect()
    }
}

#[tokio::test(start_paused = true)]
async fn every_command_arrives_once_across_a_loss_and_the_way_back() {
    let mut f = Flight::new().await;
    f.run(2000).await;
    assert_eq!(f.carrier(), "wifi");
    assert!(f.by_radio.is_empty());

    // Last heard at 1.9 s: one command was written into the silence before the
    // link was asked, and only that one can be lost.
    f.wifi = false;
    f.run(1000).await;
    assert_eq!(f.carrier(), "rtl");
    let (first, _) = f.by_radio[0];
    assert_eq!(first, 2400, "500 ms after the last word");
    assert_eq!(f.missing().len(), 1, "{:?}", f.missing());

    // Back, and clean from 3 s on; the table still says radio.
    f.lan.set_table(Some(&table(Carrier::Rtl)));
    f.wifi = true;
    f.run(30_000).await;
    assert_eq!(f.carrier(), "rtl");
    // The table lets it go back: clean and rested for long enough already.
    f.lan.set_table(Some(&table(Carrier::Wifi)));
    f.run(1000).await;
    assert_eq!(f.carrier(), "wifi");
    assert_eq!(f.missing().len(), 1, "{:?}", f.missing());
}

#[tokio::test(start_paused = true)]
async fn a_restart_of_the_table_s_writer_leaves_the_drone_on_the_link_that_works() {
    let mut f = Flight::new().await;
    f.run(1000).await;
    f.lan.set_table(None);
    f.wifi = false;
    f.run(1000).await;
    assert_eq!(f.carrier(), "rtl", "it needs no table to leave a lost link");
    // Wi-Fi is back for a minute, and nobody has decided on the way back.
    f.wifi = true;
    f.run(60_000).await;
    assert_eq!(f.carrier(), "rtl");
    // The radio goes too: Wi-Fi is there.
    f.radio = false;
    f.run(4000).await;
    assert_eq!(f.carrier(), "wifi");
}

#[tokio::test(start_paused = true)]
async fn with_no_radio_heard_the_commands_wait_or_are_counted() {
    let mut f = Flight::new().await;
    f.radio = false;
    f.run(1000).await;
    f.wifi = false;
    f.run(300).await;
    assert_eq!(f.carrier(), "wifi");
    assert!(f.by_radio.is_empty());
    // Wi-Fi answers again within the time a command may wait.
    f.wifi = true;
    f.run(1000).await;
    assert_eq!(f.missing().len(), 1, "written into the silence");

    // For good: they run out, and every one is counted.
    f.wifi = false;
    f.run(5000).await;
    f.wifi = true;
    f.run(300).await;
    let lost = f.link.queue.commands_lost() as usize;
    assert_eq!(f.missing().len(), lost + 2, "one more written blind");
}

#[tokio::test(start_paused = true)]
async fn the_operator_s_heartbeat_goes_over_both_links_whichever_carries_commands() {
    let mut f = Flight::new().await;
    f.run(2000).await;
    assert_eq!(f.beats, (20, 20));
    f.lan.set_table(Some(&table(Carrier::Rtl)));
    f.run(2000).await;
    assert_eq!(f.carrier(), "rtl");
    assert_eq!(f.beats, (40, 40));
    // One link drops: the other never missed one.
    f.wifi = false;
    f.run(5000).await;
    assert_eq!(f.beats.1, 90);
}

/// The way between the station and a drone, which the test can cut. While it is
/// cut nothing passes; a connection the station resets meanwhile is gone with
/// everything in it.
async fn air(to: SocketAddr) -> (SocketAddr, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (up, open) = watch::channel(true);
    tokio::spawn(async move {
        while let Ok((station, _)) = listener.accept().await {
            if let Ok(drone) = TcpStream::connect(to).await {
                tokio::spawn(pass(station, drone, open.clone()));
            }
        }
    });
    (at, up)
}

async fn pass(mut station: TcpStream, mut drone: TcpStream, mut open: watch::Receiver<bool>) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        if open.wait_for(|up| *up).await.is_err() {
            return;
        }
        if !matches!(station.take_error(), Ok(None)) {
            return;
        }
        let (from_station, n) = tokio::select! {
            _ = open.changed() => continue,
            ready = station.readable() => (ready.is_ok(), station.try_read(&mut buf)),
            _ = drone.readable() => (false, drone.try_read(&mut buf)),
        };
        let n = match n {
            Ok(0) => return,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return,
        };
        let to = if from_station {
            &mut drone
        } else {
            &mut station
        };
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

/// The same over real sockets: nothing written before the loss turns up once
/// Wi-Fi is back.
#[tokio::test]
async fn nothing_sent_before_a_loss_arrives_after_it() {
    let ground = ground();
    let mut one = fake_drone(1, "k1").await;
    let (at, up) = air(one.endpoint.mavlink).await;
    one.endpoint.mavlink = at;
    let lan = station(&ground, &[&one.endpoint]);
    let dedupe = ground.dedupe.clone();
    let radio = tokio::spawn(async move {
        for sequence in (0..=u8::MAX).cycle() {
            let beat = vehicle_heartbeat(1, sequence);
            locked(&dedupe).is_duplicate(1, Bearer::Radio, &beat, std::time::Instant::now());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    heard(&lan, &[Some(1)]).await;

    let (mut by_radio, mut cut_at) = (Vec::new(), None);
    for n in 0..150u16 {
        if n == 20 {
            up.send_replace(false);
            cut_at = Some(tokio::time::Instant::now());
        }
        if n == 90 {
            up.send_replace(true);
        }
        let on_air = numbers(&on_the_radio(lan.route(None, command(1, n))));
        if by_radio.is_empty() && !on_air.is_empty() {
            let took = cut_at.expect("Wi-Fi was there").elapsed();
            assert!(took < Duration::from_millis(900), "{took:?}");
        }
        by_radio.extend(on_air);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Long enough for the link to have been opened again.
    heard(&lan, &[Some(1)]).await;
    tokio::time::sleep(QUIET).await;
    radio.abort();
    let mut by_wifi = Vec::new();
    while let Ok(f) = one.received.try_recv() {
        by_wifi.extend(numbers(&f));
    }
    let all: Vec<u16> = by_wifi.iter().chain(&by_radio).copied().collect();
    let once: BTreeSet<u16> = all.iter().copied().collect();
    assert_eq!(once.len(), all.len(), "one went out twice");
    assert!(by_wifi.iter().all(|n| *n < 21), "late: {by_wifi:?}");
    let link = &lan.status()["links"][0];
    let missing = 150 - once.len() as u64;
    assert!(
        missing <= link["commands_unconfirmed"].as_u64().unwrap(),
        "{missing} lost, {link}"
    );
    assert_eq!(link["commands_lost"], 0);
}

/// Without a radio the connection is given up all the same: what was written
/// just before Wi-Fi went is not delivered when it comes back.
#[tokio::test]
async fn nothing_old_arrives_with_no_radio_either() {
    let ground = ground();
    let mut one = fake_drone(1, "k1").await;
    let (at, up) = air(one.endpoint.mavlink).await;
    one.endpoint.mavlink = at;
    let lan = station(&ground, &[&one.endpoint]);
    heard(&lan, &[Some(1)]).await;

    // A command every 20 ms: the way is cut from the 10th to the 85th.
    for n in 0..120u16 {
        if n == 10 {
            up.send_replace(false);
        }
        if n == 85 {
            while one.received.try_recv().is_ok() {}
            up.send_replace(true);
        }
        lan.route(None, command(1, n));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    heard(&lan, &[Some(1)]).await;
    lan.route(None, command(1, 500));
    tokio::time::sleep(QUIET).await;
    let mut late = Vec::new();
    while let Ok(f) = one.received.try_recv() {
        late.extend(numbers(&f));
    }
    assert!(late.contains(&500), "the link is there again");
    assert!(late.iter().all(|n| *n > 45), "{late:?}");
}

#[tokio::test(start_paused = true)]
async fn a_frame_nobody_answers_ends_the_connection_and_silence_alone_does_not() {
    let f = Flight::new().await;
    let wait = |ms| tokio::time::advance(Duration::from_millis(ms));
    f.link
        .message_for_test(&f.ground, &Bytes::from(vehicle_heartbeat(1, 1)));
    wait(2000).await;
    assert!(!f.link.overdue(), "nothing was written");
    f.link.note_written();
    wait(499).await;
    // Written later, but the first one is what counts.
    f.link.note_written();
    assert!(!f.link.overdue());
    wait(1).await;
    assert!(f.link.overdue());
    f.link
        .message_for_test(&f.ground, &Bytes::from(vehicle_heartbeat(1, 2)));
    assert!(!f.link.overdue(), "it answered");
}
