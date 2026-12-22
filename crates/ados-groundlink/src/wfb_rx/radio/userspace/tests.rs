//! The ground radio against a fake radio driver daemon on a unix socket.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ados_radio_wire::{
    decode, encode, AdapterInfo, AdapterState, Caps, ErrorCode, EventKind, Msg, RegMode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::{JoinHandle, JoinSet};

use super::*;
use ados_radio::backend::userspace::{RTL8812EU_PID, RTL8812EU_VID};

const IFACE: &str = "1-1";

/// What the fake daemon answers with, and every settings request it accepted.
struct Fake {
    version: &'static str,
    adapter: u32,
    /// Whether the asking connection must open the adapter first.
    opened: Option<u32>,
    refuse_region: bool,
    refuse_power: bool,
    /// Sent ahead of the next answer.
    event: Option<Msg>,
    log: Vec<Msg>,
}

impl Fake {
    fn answer(&mut self, m: Msg) -> Msg {
        let refuse = |code, m: &Msg| Msg::Error {
            request_type: m.type_byte(),
            code,
            message: "refused".into(),
        };
        let id = match &m {
            Msg::Hello { proto, .. } => {
                self.opened = None;
                return Msg::HelloAck {
                    proto: *proto,
                    daemon_version: self.version.into(),
                };
            }
            Msg::ListAdapters => {
                return Msg::AdapterList(vec![AdapterInfo {
                    id: self.adapter,
                    vid: RTL8812EU_VID,
                    pid: RTL8812EU_PID,
                    bus_path: IFACE.into(),
                    serial: String::new(),
                    rfe: 21,
                    state: AdapterState::Free,
                }])
            }
            Msg::OpenAdapter { id, .. }
            | Msg::CloseAdapter { id }
            | Msg::SetRegulatory { id, .. }
            | Msg::SetTxPower { id, .. }
            | Msg::SetChannel { id, .. } => *id,
            other => panic!("unexpected request {other:?}"),
        };
        if id != self.adapter {
            return refuse(ErrorCode::NoSuchAdapter, &m);
        }
        if let Msg::OpenAdapter { .. } = m {
            self.opened = Some(id);
            return Msg::OpenAck { id, caps: caps() };
        }
        if self.opened != Some(id) {
            return refuse(ErrorCode::BadRequest, &m);
        }
        let reply = match &m {
            Msg::SetRegulatory { .. } if self.refuse_region => {
                return refuse(ErrorCode::RegulatoryRefused, &m)
            }
            Msg::SetTxPower { .. } if self.refuse_power => return refuse(ErrorCode::HalFault, &m),
            Msg::SetTxPower { id, qdbm } => Msg::TxPowerAck {
                id: *id,
                applied_qdbm: *qdbm,
                readback_qdbm: *qdbm,
            },
            _ => Msg::Ok {
                request_type: m.type_byte(),
            },
        };
        self.log.push(m);
        reply
    }
}

fn caps() -> Caps {
    Caps {
        tx_5g: true,
        tx_2g: false,
        rx_2g: true,
        widths: 0x1f,
        ldpc: true,
        stbc: true,
        max_nss: 2,
        tx_qdbm_min: 0,
        tx_qdbm_max: 80,
        hop_us_typ: 2500,
    }
}

async fn serve(mut s: UnixStream, fake: Arc<Mutex<Fake>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(n @ 1..) = s.read(&mut chunk).await {
        buf.extend_from_slice(&chunk[..n]);
        while let Ok((m, used)) = decode(&buf) {
            buf.drain(..used);
            let mut out = Vec::new();
            {
                let mut f = fake.lock().unwrap();
                if let Some(ev) = f.event.take() {
                    encode(&ev, &mut out);
                }
                encode(&f.answer(m), &mut out);
            }
            if s.write_all(&out).await.is_err() {
                return;
            }
        }
    }
}

struct Daemon {
    fake: Arc<Mutex<Fake>>,
    dir: tempfile::TempDir,
    task: JoinHandle<()>,
}

impl Daemon {
    fn start() -> Self {
        let fake = Arc::new(Mutex::new(Fake {
            version: "0.3.0",
            adapter: 1,
            opened: None,
            refuse_region: false,
            refuse_power: false,
            event: None,
            log: Vec::new(),
        }));
        let dir = tempfile::tempdir().unwrap();
        let task = Self::listen(&dir, &fake);
        Self { fake, dir, task }
    }

    fn listen(dir: &tempfile::TempDir, fake: &Arc<Mutex<Fake>>) -> JoinHandle<()> {
        let path = dir.path().join("radiod.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(path).unwrap();
        let fake = Arc::clone(fake);
        tokio::spawn(async move {
            // Dropped with this task, which closes every connection.
            let mut conns = JoinSet::new();
            while let Ok((s, _)) = listener.accept().await {
                conns.spawn(serve(s, Arc::clone(&fake)));
            }
        })
    }

    async fn restart(&mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
        self.task = Self::listen(&self.dir, &self.fake);
    }

    fn radio(&self) -> UserspaceRadio {
        let path = self.dir.path().join("radiod.sock");
        UserspaceRadio::on_socket(path.to_string_lossy().into_owned(), 20)
    }

    fn set(&self, f: impl FnOnce(&mut Fake)) {
        f(&mut self.fake.lock().unwrap());
    }

    /// The settings accepted since the last call.
    fn take_log(&self) -> Vec<Msg> {
        std::mem::take(&mut self.fake.lock().unwrap().log)
    }
}

const STEP: IfaceBringUp = IfaceBringUp {
    transmit: true,
    tx_power_dbm: 20,
    tx_power_max_dbm: 15,
    unrestricted: false,
    channel: 149,
    country: Some(*b"US"),
};

fn region(id: u32) -> Msg {
    Msg::SetRegulatory {
        id,
        mode: RegMode::Pinned,
        country: *b"US",
    }
}

fn power(id: u32) -> Msg {
    Msg::SetTxPower { id, qdbm: 60 }
}

fn channel(id: u32, number: u8, fast: bool) -> Msg {
    Msg::SetChannel {
        id,
        number,
        width_mhz: 20,
        sec: ados_radio_wire::SecOffset::None,
        fast,
    }
}

async fn tune(radio: &UserspaceRadio, number: u8) -> bool {
    tokio::time::timeout(Duration::from_secs(5), radio.set_channel(IFACE, number))
        .await
        .expect("a retune never hangs")
}

/// A radio brought up on channel 149, with the bring-up checked.
async fn brought_up(d: &Daemon) -> UserspaceRadio {
    let radio = d.radio();
    radio.bring_up_iface(IFACE, STEP).await;
    assert_eq!(d.take_log(), [region(1), power(1), channel(1, 149, false)]);
    assert_eq!(radio.live_channel(IFACE).await, Some(149));
    radio
}

#[tokio::test]
async fn a_new_id_after_a_replug_is_picked_up_on_the_next_tune() {
    let d = Daemon::start();
    let radio = brought_up(&d).await;
    assert!(tune(&radio, 157).await);
    assert_eq!(d.take_log(), [channel(1, 157, true)]);

    d.set(|f| f.adapter = 7);
    assert!(tune(&radio, 161).await);
    assert_eq!(d.take_log(), [region(7), power(7), channel(7, 161, false)]);
    assert!(tune(&radio, 165).await);
    assert_eq!(d.take_log(), [channel(7, 165, true)]);
}

#[tokio::test]
async fn an_unplug_or_fault_of_a_held_adapter_reopens_it_on_the_next_tune() {
    let d = Daemon::start();
    let radio = brought_up(&d).await;
    for (id, kind, reopened) in [
        (1, EventKind::Unplugged, true),
        (1, EventKind::FwFault, true),
        (1, EventKind::ThermalRelock, false),
        (9, EventKind::Unplugged, false),
    ] {
        // The event reaches the client ahead of this tune's answer.
        d.set(|f| {
            f.event = Some(Msg::Event {
                id,
                kind,
                detail: 0,
            })
        });
        assert!(tune(&radio, 153).await);
        d.take_log();
        assert!(tune(&radio, 157).await);
        let want = if reopened {
            vec![region(1), power(1), channel(1, 157, false)]
        } else {
            vec![channel(1, 157, true)]
        };
        assert_eq!(d.take_log(), want, "{kind:?} for adapter {id}");
    }
}

#[tokio::test]
async fn a_refused_region_leaves_power_and_channel_unset() {
    let d = Daemon::start();
    d.set(|f| f.refuse_region = true);
    let radio = d.radio();
    assert!(radio.0.bring_up(IFACE, STEP).await.is_err());
    assert_eq!(d.take_log(), []);
    assert_eq!(radio.live_channel(IFACE).await, None);
    // A retune does not slip past the missing region.
    assert!(!tune(&radio, 157).await);
    assert_eq!(d.take_log(), []);

    d.set(|f| f.refuse_region = false);
    assert!(tune(&radio, 157).await);
    assert_eq!(d.take_log(), [region(1), power(1), channel(1, 157, false)]);
}

#[tokio::test]
async fn a_refused_power_still_tunes() {
    let d = Daemon::start();
    d.set(|f| f.refuse_power = true);
    let radio = d.radio();
    radio.bring_up_iface(IFACE, STEP).await;
    assert_eq!(d.take_log(), [region(1), channel(1, 149, false)]);
    assert_eq!(radio.live_channel(IFACE).await, Some(149));
}

#[tokio::test]
async fn a_daemon_restart_is_recovered_on_the_next_request() {
    let mut d = Daemon::start();
    let radio = brought_up(&d).await;
    assert_eq!(radio.driver_version().as_deref(), Some("0.3.0"));

    d.set(|f| {
        f.version = "0.4.0";
        f.adapter = 3;
    });
    d.restart().await;
    assert!(tune(&radio, 157).await);
    assert_eq!(d.take_log(), [region(3), power(3), channel(3, 157, false)]);
    assert_eq!(radio.driver_version().as_deref(), Some("0.4.0"));
}

#[tokio::test]
async fn a_released_adapter_is_not_reopened_by_a_late_tune() {
    let d = Daemon::start();
    let radio = brought_up(&d).await;
    radio.release(IFACE).await;
    assert_eq!(d.take_log(), [Msg::CloseAdapter { id: 1 }]);
    assert!(!tune(&radio, 157).await);
    assert_eq!(d.take_log(), []);
    assert_eq!(radio.driver_version(), None);
}
