//! Host-service facade the dispatcher routes through.
//!
//! The dispatcher does not talk to the agent's real services directly. It
//! talks to this facade: one orchestration object between the IPC handler and
//! the real modules (MAVLink router, telemetry pump, config store, command
//! sockets) so the host code is testable without booting the full agent.
//!
//! Capability checks happen in the dispatcher before the handler runs. The
//! facade does not re-check, except for the payload-gated methods named on
//! [`HostServices`]. The event bus is not on this trait: it is an in-process
//! fanout owned by the server itself (see [`crate::handlers`]).
//!
//! Every method is required. A host serves the whole surface, so a method the
//! contract lists is never silently answered by a placeholder; a node without
//! the backing service answers through the host's own degrade path
//! (`not_available`, an empty stream).

mod flight;
mod types;

use std::future::Future;
use std::sync::Arc;

use rmpv::Value;

pub use flight::FlightServices;
pub use types::{not_implemented, AuxDatagramRx, HostError, HostResult};

/// The slice of host services the dispatcher needs.
///
/// Each method takes the calling `plugin_id` and the request `args` (a msgpack
/// map) and returns a msgpack-map result. The flight-control methods
/// (setpoints and the pilot's motion lease) are on the [`FlightServices`]
/// supertrait.
///
/// The payload-gated methods (`mavlink_send`, `mavlink_register_component`,
/// `cloud_publish`, `vision_publish_detection`) additionally take the caller's
/// `granted_caps`: their capability gate is decided from the request payload
/// (the pose-inject / VIO-component classification, the component kind, the
/// detection stream, the tracker fields), so it runs inside the handler after
/// argument validation. The other methods are fully gated at the dispatch
/// level and do not see the caps.
pub trait HostServices: FlightServices + Send + Sync + 'static {
    /// A receiver for the vehicle-state snapshot fanout. The server obtains one
    /// per `telemetry.subscribe` and pushes each snapshot, paced to at most
    /// [`TELEMETRY_STATE_MAX_HZ`](ados_protocol::plugin::TELEMETRY_STATE_MAX_HZ),
    /// as an `event.deliver` on
    /// [`TELEMETRY_STATE_TOPIC`](ados_protocol::plugin::TELEMETRY_STATE_TOPIC).
    ///
    /// Returned even while the state socket is down: a node with no flight
    /// controller is a resting state, not an error a plugin has to handle.
    /// `None` arms no stream and the subscription stays quiet.
    fn telemetry_state_stream(
        &self,
        plugin_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Arc<Value>>>;

    /// Merge a plugin-published channel into the telemetry the GCS receives.
    fn telemetry_extend(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// The flight controller's main mission as the router's mirror holds it.
    fn mission_read(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Write one MAVLink frame to the flight controller. Gates on the payload
    /// (pose-inject msg ids, VIO component id) after arg validation, so it
    /// takes the caller's `granted_caps`.
    fn mavlink_send(
        &self,
        plugin_id: &str,
        args: &Value,
        granted_caps: &std::collections::BTreeSet<String>,
    ) -> Result<HostResult, HostError>;

    /// Write raw MSP bytes (already framed by the plugin's codec) to a
    /// Betaflight / iNav / KISS FC over `/run/ados/msp.sock`. The MSP byte plane
    /// is opaque to the host — unlike `mavlink_send` there is no EKF-pose scan or
    /// component gate, because MSP carries no such frames; the whole gate is the
    /// dispatch-level `msp.write` capability. `args` carries `msg_bytes`.
    fn msp_send(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Send one application payload over a MAVLink TUNNEL frame tagged with a
    /// private `payload_type`. The host validates the request (a private
    /// payload_type strictly above the registered range, a payload within the
    /// fixed TUNNEL width), builds the single TUNNEL frame, and writes it to the
    /// MAVLink socket the router forwards on the link. The tunnel is a
    /// transparent opaque pipe: the host applies no application semantics, so any
    /// per-payload integrity (an HMAC, a replay counter) lives inside the payload.
    /// Fully gated at the dispatch level on the tunnel capability.
    fn mavlink_tunnel_send(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Reserve a MAVLink component id. Gates on the requested component kind
    /// after arg validation, so it takes the caller's `granted_caps`. The
    /// reservation belongs to `session`, the connection that made it, and is
    /// dropped in [`Self::release_session`] unless a newer session renewed it.
    fn mavlink_register_component(
        &self,
        plugin_id: &str,
        session: u64,
        args: &Value,
        granted_caps: &std::collections::BTreeSet<String>,
    ) -> Result<HostResult, HostError>;

    /// Replace this plugin's video sources. Forwarded to the supervisor's video
    /// command socket, which persists the list and restarts the video pipeline
    /// before it replies, so the forward waits out that restart.
    fn video_source_set(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Read one of the calling plugin's config values.
    fn config_get(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Store one config value. Async because the host validates against the
    /// plugin's declared parameter schema and persists the store, both file
    /// work that must not run on a runtime worker.
    fn config_set(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Spawn one binary from the plugin's manifest allowlist.
    fn process_spawn(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Set the content of the host's reserved data-driven display page (title,
    /// label/value rows, touch zones) by writing the page sidecar the display
    /// service reads. The page is one shared surface owned by the connection
    /// (`session`) that set it; another plugin's write is refused while that
    /// connection is live. Fully gated at the dispatch level on the display
    /// capability.
    fn display_page_set(
        &self,
        plugin_id: &str,
        session: u64,
        args: &Value,
    ) -> Result<HostResult, HostError>;

    /// Whether `plugin_id` owns the reserved display page, so a tap on it may
    /// reach that plugin.
    fn display_page_owned_by(&self, plugin_id: &str) -> bool;

    /// Drive a host GPIO output line (a status buzzer or LED) high or low,
    /// forwarded to the GPIO-output service's command socket. Fully gated at the
    /// dispatch level on the GPIO-output capability.
    fn gpio_output_set(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Play a bounded buzzer/LED beep pattern on a host GPIO output line,
    /// forwarded to the GPIO-output service's command socket, which clamps the
    /// pattern into the safe bounds before driving the line.
    fn gpio_buzzer_beep(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Open an additive auxiliary application stream on the radio link,
    /// forwarded to the radio service's auxiliary command socket, which brings
    /// up a transmit/receive pair on a separate radio-port from the data and
    /// control planes. The pair never starts on its own: only this explicit open
    /// brings it up, and the matching close (or the owning connection ending)
    /// tears it down. One connection (`session`) owns the stream at a time; an
    /// open while another owns it is refused.
    fn radio_aux_stream_open(
        &self,
        plugin_id: &str,
        session: u64,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Close the auxiliary application stream the calling connection opened. A
    /// close from a connection that does not own the stream is refused without
    /// reaching the radio service.
    fn radio_aux_stream_close(
        &self,
        plugin_id: &str,
        session: u64,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Send one application datagram on the auxiliary stream the calling
    /// connection opened: validate the channel, encode the aux frame, and
    /// forward it to the radio service's auxiliary command socket. A send from
    /// a connection that does not own the stream is refused.
    fn radio_aux_stream_send(
        &self,
        plugin_id: &str,
        session: u64,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// A receiver for the auxiliary-stream application-datagram fanout. The
    /// server obtains one per `radio.aux_stream.subscribe` and pushes each
    /// `(channel, payload)` to the plugin as a `radio.aux_stream.deliver`
    /// envelope, while [`aux_stream_owned_by`](Self::aux_stream_owned_by) holds
    /// for the subscribing connection. A connection that does not own the
    /// stream is refused: the datagrams are the owner's application traffic.
    /// The receiver is returned even when the radio service is down, so the
    /// subscription succeeds and stays quiet while the reader retries.
    fn radio_aux_stream_subscribe_stream(
        &self,
        plugin_id: &str,
        session: u64,
    ) -> Result<Option<AuxDatagramRx>, HostError>;

    /// Whether the connection `(plugin_id, session)` owns the auxiliary
    /// stream.
    fn aux_stream_owned_by(&self, plugin_id: &str, session: u64) -> bool;

    /// Release whatever the host holds for `plugin_id` as a whole (not per
    /// connection) once it stops being served: its display page, its
    /// registered vision models.
    fn release_plugin(&self, plugin_id: &str) -> impl Future<Output = ()> + Send;

    /// Publish one message `{stream, payload: bytes}` on the plugin's own cloud
    /// stream through the cloud relay. Gated at the dispatch level on
    /// `cloud.publish`; publishing on the shared detection stream additionally
    /// needs `vision.detection.publish`, checked against `granted_caps`.
    fn cloud_publish(
        &self,
        plugin_id: &str,
        args: &Value,
        granted_caps: &std::collections::BTreeSet<String>,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Write one record `{collection, key, data}` into the plugin's own cloud
    /// collection through the cloud relay. Gated at the dispatch level on
    /// `cloud.records`.
    fn cloud_records_put(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Report the perception-offload link the plugin holds
    /// `{paired, bearer_acceptable, target?, device_id?, model_id?}`. The host
    /// verifies the target answers, records the plugin as the link's owner, and
    /// writes the offload-link sidecar the perception-tier decision reads.
    /// Gated at the dispatch level on `vision.offload.advertise`.
    fn offload_advertise(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Read the node facts ([`ados_protocol::node_info::NodeInfo`]): profile,
    /// board, ground-station role, camera readiness and main-stream geometry.
    /// Takes no arguments. Gated at the dispatch level on `node.info.read`.
    /// Async because the sources are read off disk.
    fn node_info(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Publish one of the plugin's declared listen ports over mDNS
    /// ([`ados_protocol::plugin_mdns::AdvertiseRequest`]). The record belongs
    /// to `session`, the connection that made the call, and is withdrawn in
    /// [`Self::release_session`]. Gated at the dispatch level on
    /// `network.listen`; the port is also checked against the plugin's declared
    /// `listen_ports`.
    fn mdns_advertise(
        &self,
        plugin_id: &str,
        session: u64,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Browse the local network for one service type
    /// ([`ados_protocol::plugin_mdns::BrowseRequest`]) and return every
    /// instance resolved inside the window. Gated at the dispatch level on
    /// `network.outbound`.
    fn mdns_browse(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Open a WHEP playback session on a configured camera, named by its id
    /// ([`ados_protocol::media_relay::WhepOfferRequest`]) and return the
    /// answer plus an opaque location, remembered as `plugin_id`'s. Gated at
    /// the dispatch level on `video.whep.relay`.
    fn whep_offer(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Close a WHEP session ([`ados_protocol::media_relay::WhepCloseRequest`])
    /// whose location this host returned to `plugin_id`; any other location
    /// is refused. Gated at the dispatch level on `video.whep.relay`.
    fn whep_close(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Store a rig document through the control plane's rig route
    /// ([`ados_protocol::media_relay::RigWriteRequest`]) and return its status
    /// and body. Gated at the dispatch level on `sensors.rig.write`.
    fn sensors_rig_write(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Open a connection session for `plugin_id` and return its id. Resources
    /// the plugin acquires from now on are tagged with it, so a reconnect's
    /// new session and the old session's teardown can overlap without the
    /// teardown releasing what the new session holds.
    fn begin_session(&self, plugin_id: &str) -> u64;

    /// Release the per-session host resources `session` acquired when its
    /// connection drops (component reservations, telemetry channels, the aux
    /// stream, offload sessions). Anything a newer session of the same plugin
    /// re-acquired is left alone. Async because closing the aux stream is a
    /// command-socket round trip.
    fn release_session(&self, plugin_id: &str, session: u64) -> impl Future<Output = ()> + Send;

    /// A receiver for the MAVLink frame fanout. The server obtains one per
    /// `mavlink.subscribe` and pushes each frame whose id matches to the plugin
    /// as a `mavlink.deliver` envelope. `None` when the router link is not
    /// wired: the subscription then succeeds and stays quiet.
    fn mavlink_subscribe_stream(
        &self,
        plugin_id: &str,
        msg_name: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>>;

    /// A receiver for the MSP byte fanout. The server obtains one per
    /// `msp.subscribe` and pushes each FC->host chunk to the plugin as an
    /// `msp.deliver` event. Unlike MAVLink there is no msg-name filter: MSP has
    /// no per-message topic, so a subscriber receives the whole raw stream and
    /// its own codec parses it. `None` on a node with no MSP FC, which stays
    /// quiet rather than erroring.
    fn msp_subscribe_stream(
        &self,
        plugin_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>>;

    /// A receiver for the vision engine's frame-descriptor fanout. The server
    /// obtains one per `vision.subscribe_frames` and pushes each descriptor to
    /// the plugin as a `vision.deliver` envelope. The bytes are an encoded
    /// `ados_protocol::framebus::FrameDescriptor`; the pixels live in the
    /// shared-memory ring the descriptor names. Returned whenever the vision
    /// link is wired, engine connected or not; it starts delivering once it
    /// connects.
    fn vision_subscribe_stream(
        &self,
        plugin_id: &str,
        camera_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>>;

    /// A receiver for the vision engine's detection-batch fanout. The server
    /// obtains one per `vision.subscribe_detections` and pushes each batch to
    /// the plugin as a `vision.deliver_detection` event. The bytes are an
    /// encoded `ados_protocol::framebus::DetectionBatch`. `embeddings` is the
    /// subscriber's opt-in to per-detection appearance embeddings (the
    /// `embedding` / `embedding_model` detection attributes).
    fn vision_subscribe_detection_stream(
        &self,
        plugin_id: &str,
        camera_id: &str,
        embeddings: bool,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>>;

    /// A stream of front-panel button presses. The server obtains one per
    /// `button.subscribe` and pushes each press to the plugin as a
    /// `button.deliver` event. The bytes are a JSON-encoded
    /// [`ados_protocol::buttons::ButtonPress`]. `None` on a node without a
    /// button bus: the subscription succeeds and stays quiet, so "no buttons
    /// here" is not an error a plugin has to handle.
    fn button_subscribe_stream(
        &self,
        plugin_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>>;

    /// A receiver for the reserved plugin display page's touch-zone taps. The
    /// server obtains one per `display.zone.subscribe` and pushes each `key` to
    /// the plugin as a `display.zone.tapped` envelope. `None` on a node without
    /// a display: the subscription succeeds and stays quiet.
    fn display_zone_tap_stream(
        &self,
        plugin_id: &str,
    ) -> Option<tokio::sync::broadcast::Receiver<Vec<u8>>>;

    /// Register an inference model with the vision engine, proxied to
    /// `/run/ados/vision.sock`.
    fn vision_register_model(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Read the calling plugin's own resolved model-delivery status
    /// (`{models: [...]}`). Unlike the other vision methods this does not proxy
    /// to the engine: the resolution lives on the plugin install record, read
    /// by `plugin_id`.
    fn vision_read_model(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Run a registered model against one frame on the engine's shared backend
    /// and return the detections. Proxied to the engine over the vision socket.
    fn vision_infer(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Publish a detection batch on `vision.detection`, proxied to the engine,
    /// which fans it out to overlay consumers and any subscribed plugin. The
    /// batch is bound to the publishing plugin first: its `model_id` goes under
    /// the plugin's namespace, and its tracker fields (`lock_state`, `track_id`)
    /// are cleared unless `granted_caps` holds `vision.track.designate`, the
    /// grant that may already set a lock.
    fn vision_publish_detection(
        &self,
        plugin_id: &str,
        args: &Value,
        granted_caps: &std::collections::BTreeSet<String>,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Set the engine's follow target: lock a camera's tracker onto a specific
    /// box. Proxied to the engine over its socket.
    fn vision_designate_track(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Take, renew or release the plugin's lease on the engine's detector for
    /// one camera. Proxied to the engine over its socket with the plugin's id
    /// stamped as the lease owner.
    fn vision_request_detection(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Set exposure, gain or auto exposure on a camera the vision engine owns
    /// ([`ados_protocol::camera_control::CameraControlRequest`]) and return
    /// the engine's read-back ([`ados_protocol::camera_control::CameraControlResult`]).
    /// Gated at the dispatch level on `camera.control.write`. Proxied to the
    /// engine over its socket.
    fn camera_control_set(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;
}

#[cfg(test)]
mod tests;
