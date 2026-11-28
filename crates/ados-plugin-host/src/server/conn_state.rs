//! One connection's serving state: the streams it armed, the forwarders that
//! feed them, and its detached host calls.

use super::*;

/// One push stream a connection has armed, keyed by the subscribe method
/// that armed it. A keyed stream carries its key (an event pattern, a
/// MAVLink message name, a camera id with `""` for every camera); the rest
/// are one per connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Subscription {
    Event(String),
    Mavlink(String),
    VisionFrames(String),
    Detections(String),
    Button,
    Msp,
    AuxStream,
    DisplayZone,
    Telemetry,
}

impl Subscription {
    /// The subscribe method that arms this stream, whose capability it needs.
    pub(super) fn method(&self) -> Method {
        match self {
            Self::Event(_) => Method::EventSubscribe,
            Self::Mavlink(_) => Method::MavlinkSubscribe,
            Self::VisionFrames(_) => Method::VisionSubscribeFrames,
            Self::Detections(_) => Method::VisionSubscribeDetections,
            Self::Button => Method::ButtonSubscribe,
            Self::Msp => Method::MspSubscribe,
            Self::AuxStream => Method::RadioAuxStreamSubscribe,
            Self::DisplayZone => Method::DisplayZoneSubscribe,
            Self::Telemetry => Method::TelemetrySubscribe,
        }
    }
}

/// The sending ends of a connection's merged delivery channels, one per push
/// kind. Each forwarder feeds one; the serve loop is the single writer.
pub(super) struct Sinks {
    pub(super) mavlink: mpsc::Sender<MavlinkDelivery>,
    pub(super) vision: mpsc::Sender<VisionDelivery>,
    pub(super) detections: mpsc::Sender<DetectionDelivery>,
    pub(super) button: mpsc::Sender<Vec<u8>>,
    pub(super) msp: mpsc::Sender<Vec<u8>>,
    pub(super) aux: mpsc::Sender<(u8, Vec<u8>)>,
    pub(super) display_zone: mpsc::Sender<Vec<u8>>,
    pub(super) telemetry: mpsc::Sender<Arc<Value>>,
}

/// The receiving ends of [`Sinks`], drained by the serve loop's select.
pub(super) struct Streams {
    pub(super) mavlink: mpsc::Receiver<MavlinkDelivery>,
    pub(super) vision: mpsc::Receiver<VisionDelivery>,
    pub(super) detections: mpsc::Receiver<DetectionDelivery>,
    pub(super) button: mpsc::Receiver<Vec<u8>>,
    pub(super) msp: mpsc::Receiver<Vec<u8>>,
    pub(super) aux: mpsc::Receiver<(u8, Vec<u8>)>,
    pub(super) display_zone: mpsc::Receiver<Vec<u8>>,
    pub(super) telemetry: mpsc::Receiver<Arc<Value>>,
}

/// A connection's armed streams and the sinks their forwarders feed.
pub(super) struct StreamSubs {
    armed: Vec<Subscription>,
    pub(super) sinks: Sinks,
}

impl StreamSubs {
    /// Whether `sub` is already armed on this connection.
    pub(super) fn contains(&self, sub: &Subscription) -> bool {
        self.armed.contains(sub)
    }

    /// Record `sub` as armed.
    pub(super) fn arm(&mut self, sub: Subscription) {
        self.armed.push(sub);
    }

    /// The armed event-bus patterns.
    pub(super) fn events(&self) -> impl Iterator<Item = &str> {
        self.armed.iter().filter_map(|s| match s {
            Subscription::Event(p) => Some(p.as_str()),
            _ => None,
        })
    }

    /// Keep only the armed streams `keep` accepts.
    pub(super) fn retain(&mut self, keep: impl FnMut(&Subscription) -> bool) {
        self.armed.retain(keep);
    }
}

/// Everything one connection holds while it serves: its armed streams, the
/// forwarder tasks feeding them, and the slow host calls running detached.
pub(super) struct ConnState {
    pub(super) subs: StreamSubs,
    pub(super) forwarders: Forwarders,
    pub(super) in_flight: JoinSet<DetachedReply>,
}

impl ConnState {
    /// A connection with nothing armed, and the receivers its serve loop
    /// drains. MAVLink, vision and MSP carry bursts, so their channels are
    /// deep; telemetry keeps only the newest snapshot, so its channel holds
    /// one.
    pub(super) fn new() -> (Self, Streams) {
        let (mavlink, mavlink_rx) = mpsc::channel(256);
        let (vision, vision_rx) = mpsc::channel(256);
        let (detections, detections_rx) = mpsc::channel(256);
        let (button, button_rx) = mpsc::channel(64);
        let (msp, msp_rx) = mpsc::channel(256);
        let (aux, aux_rx) = mpsc::channel(64);
        let (display_zone, display_zone_rx) = mpsc::channel(64);
        let (telemetry, telemetry_rx) = mpsc::channel(1);
        let state = ConnState {
            subs: StreamSubs {
                armed: Vec::new(),
                sinks: Sinks {
                    mavlink,
                    vision,
                    detections,
                    button,
                    msp,
                    aux,
                    display_zone,
                    telemetry,
                },
            },
            forwarders: Forwarders::default(),
            in_flight: JoinSet::new(),
        };
        let streams = Streams {
            mavlink: mavlink_rx,
            vision: vision_rx,
            detections: detections_rx,
            button: button_rx,
            msp: msp_rx,
            aux: aux_rx,
            display_zone: display_zone_rx,
            telemetry: telemetry_rx,
        };
        (state, streams)
    }
}

/// The per-subscription forwarder tasks of one connection, each tagged with
/// the subscribe method that armed it, so a revoke can stop exactly the
/// streams it no longer covers.
#[derive(Default)]
pub(super) struct Forwarders(pub(super) Vec<(Method, JoinHandle<()>)>);

impl Forwarders {
    pub(super) fn push(&mut self, method: Method, task: JoinHandle<()>) {
        self.0.push((method, task));
    }

    /// Abort and drop every forwarder whose method `revoked` selects.
    pub(super) fn abort_where(&mut self, revoked: impl Fn(Method) -> bool) {
        self.0.retain(|(method, task)| {
            if revoked(*method) {
                task.abort();
                false
            } else {
                true
            }
        });
    }

    pub(super) fn abort_all(self) {
        for (_, task) in self.0 {
            task.abort();
        }
    }
}
