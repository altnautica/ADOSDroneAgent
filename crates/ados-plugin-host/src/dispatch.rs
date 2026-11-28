//! Method dispatch table and the capability gate.
//!
//! The gate every request passes through: re-check token expiry, look up the
//! method, then refuse an ungranted caller before the handler runs.
//!
//! The `method -> required_cap` mapping is NOT carried here. It is the
//! generated [`ados_protocol::dispatch::DISPATCH_METHODS`] const, the single
//! source of truth shared with the plugin runtime (whose generated copy is
//! `src/ados/plugins/_dispatch_generated.py`). The enum below is the typed
//! handler handle the host routes on; [`Method::required_cap`] resolves through
//! the generated table by wire name so the two can never drift, and a test in
//! this module locks the enum's wire-name coverage to the generated set.
//!
//! `None` for the required cap means the method is either ungated (the event
//! surface, `ping` and the plugin-scoped config) or gated inline by the handler
//! itself (the component-kind / pose-inject classification).

use std::collections::BTreeSet;

use ados_protocol::buttons::SUBSCRIBE as BUTTON_SUBSCRIBE;
use ados_protocol::camera_control::CAMERA_CONTROL_METHOD;
use ados_protocol::dispatch::required_cap_for;
use ados_protocol::framebus::methods as vision_methods;
use ados_protocol::media_relay::{RIG_WRITE_METHOD, WHEP_CLOSE_METHOD, WHEP_OFFER_METHOD};
use ados_protocol::node_info::METHOD as NODE_INFO;
use ados_protocol::plugin_mdns::{
    ADVERTISE_METHOD as MDNS_ADVERTISE, BROWSE_METHOD as MDNS_BROWSE,
};

/// Declares [`Method`], its wire names and [`Method::ALL`] from one list, so
/// the variant set, the wire mapping and the iteration order cannot drift: a
/// variant exists only with its wire name, and `ALL` is every variant.
macro_rules! methods {
    ($( $(#[$doc:meta])* $variant:ident => $wire:expr, )*) => {
        /// One dispatchable plugin-to-host method. Exhaustive over the
        /// plugin-to-host rows of the generated dispatch table (locked by
        /// `enum_matches_generated_table`).
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Method {
            $( $(#[$doc])* $variant, )*
        }

        impl Method {
            /// Every variant, in declaration order.
            pub const ALL: &'static [Method] = &[ $( Method::$variant, )* ];

            /// The exact wire string for this method, the inverse of
            /// [`Self::from_wire`]. Used to resolve the dispatch-level cap
            /// through the generated table.
            pub fn wire_name(self) -> &'static str {
                match self {
                    $( Method::$variant => $wire, )*
                }
            }
        }
    };
}

methods! {
    /// Publish on the event bus (per-topic check inline in the handler).
    EventPublish => "event.publish",
    /// Subscribe on the event bus (per-topic check inline in the handler).
    EventSubscribe => "event.subscribe",
    Ping => "ping",
    TelemetrySubscribe => "telemetry.subscribe",
    TelemetryExtend => "telemetry.extend",
    MissionRead => "mission.read",
    MavlinkSubscribe => "mavlink.subscribe",
    MavlinkSend => "mavlink.send",
    MspSubscribe => "msp.subscribe",
    MspSend => "msp.send",
    /// Send one application payload over a MAVLink TUNNEL frame (a private
    /// payload_type), a transparent opaque pipe on the existing link.
    MavlinkTunnelSend => "mavlink.tunnel.send",
    MavlinkRegisterComponent => "mavlink.register_component",
    /// Set exposure, gain or auto exposure on a camera the vision engine owns;
    /// the host relays it to the engine, which applies and reads it back.
    CameraControlSet => CAMERA_CONTROL_METHOD,
    /// Declare the pipeline's camera/stream source list. The host forwards it
    /// to the supervisor's video command socket, which persists the source
    /// list and restarts the video service.
    VideoSourceSet => "video.source.set",
    ConfigGet => "config.get",
    ConfigSet => "config.set",
    /// Vendor binary spawn.
    ProcessSpawn => "process.spawn",
    /// Set the reserved data-driven display page's content.
    DisplayPageSet => "display.page.set",
    DisplayZoneSubscribe => "display.zone.subscribe",
    /// Drive a status buzzer/LED line.
    GpioOutputSet => "gpio.output.set",
    /// Play a bounded buzzer/LED beep pattern.
    GpioBuzzerBeep => "gpio.buzzer.beep",
    /// Send one guided-mode position/velocity setpoint to the FC.
    GuidedSetpointSend => "flight.guided_setpoint.send",
    /// Send one attitude/body-rate + thrust setpoint (SET_ATTITUDE_TARGET).
    RateSetpointSend => "flight.rate_setpoint.send",
    /// The pilot's motion lease, its goals and the operator's stick nudges.
    FlightLeaseAcquire => "flight.lease.acquire",
    FlightLeaseRelease => "flight.lease.release",
    FlightGoalSend => "flight.goal.send",
    FlightSticksSubscribe => "flight.sticks.subscribe",
    /// Open / close / use an additive auxiliary application stream on the
    /// radio link.
    RadioAuxStreamOpen => "radio.aux_stream.open",
    RadioAuxStreamClose => "radio.aux_stream.close",
    RadioAuxStreamSend => "radio.aux_stream.send",
    RadioAuxStreamSubscribe => "radio.aux_stream.subscribe",
    /// Publish on the plugin's own cloud stream.
    CloudPublish => "cloud.publish",
    /// Write a record into the plugin's own cloud collection.
    CloudRecordsPut => "cloud.records.put",
    /// Report the perception-offload link the plugin holds.
    OffloadAdvertise => "offload.advertise",
    /// Node facts: profile, board, ground-station role, camera readiness and
    /// main-stream geometry, read from the agent's own sources.
    NodeInfo => NODE_INFO,
    /// Publish one of the plugin's declared listen ports over mDNS. The host
    /// runs the responder; a sandboxed plugin cannot bind the multicast port.
    MdnsAdvertise => MDNS_ADVERTISE,
    /// Browse the local network for one service type.
    MdnsBrowse => MDNS_BROWSE,
    /// Open a WHEP playback session on a published camera leg.
    WhepOffer => WHEP_OFFER_METHOD,
    /// Close a WHEP session the plugin opened.
    WhepClose => WHEP_CLOSE_METHOD,
    /// Store a rig document through the control plane's rig route.
    RigWrite => RIG_WRITE_METHOD,
    /// Vision: the engine owns the cameras and the inference backend; the
    /// host proxies these to it over its socket.
    VisionSubscribeFrames => vision_methods::SUBSCRIBE_FRAMES,
    VisionRegisterModel => vision_methods::REGISTER_MODEL,
    VisionReadModel => vision_methods::READ_MODEL,
    VisionInfer => vision_methods::INFER,
    VisionPublishDetection => vision_methods::PUBLISH_DETECTION,
    VisionSubscribeDetections => vision_methods::SUBSCRIBE_DETECTIONS,
    VisionDesignateTrack => vision_methods::DESIGNATE_TRACK,
    /// Lease the engine's detector on a camera (renew by repeating, release
    /// with a zero hold).
    VisionRequestDetection => vision_methods::REQUEST_DETECTION,
    /// Arm the per-connection front-panel button push stream.
    ButtonSubscribe => BUTTON_SUBSCRIBE,
}

impl Method {
    /// Resolve the wire method name to a [`Method`]. Returns `None` for an
    /// unknown method, which the gate maps to `unknown method <m>`.
    pub fn from_wire(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|m| m.wire_name() == name)
    }

    /// The capability the dispatch loop requires before routing, or `None` for
    /// the ungated / inline-gated methods. Resolved through the generated
    /// [`ados_protocol::dispatch::DISPATCH_METHODS`] table by wire name, so
    /// the host and the plugin runtime share one source of truth.
    ///
    /// Every [`Method`] is a known generated method (locked by
    /// `enum_matches_generated_table`), so the outer lookup never misses; the
    /// `.flatten()` collapses a (theoretical, test-prevented) miss to `None` —
    /// the same value the live [`gate`] reads, with no runtime panic. The gate
    /// itself rejects unknown wire methods before this is ever reached, so a
    /// `None` here only ever means "no dispatch-level gate".
    pub fn required_cap(self) -> Option<&'static str> {
        required_cap_for(self.wire_name()).flatten()
    }
}

/// The outcome of gating one request, before any handler runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// The request may run the named method's handler.
    Allow(Method),
    /// The token aged past `expires_at`; reply with the exact `token_expired`
    /// error so the runner can request a fresh token.
    TokenExpired,
    /// No such method. The string carries the exact `unknown method <m>` body.
    UnknownMethod(String),
    /// The caller lacks the dispatch-level capability. The string carries the
    /// exact `capability_denied: <cap>` body.
    CapabilityDenied(String),
}

/// Error-body string constants and builders. These are the exact wire strings
/// the Python server emits, kept in one place so the server and the tests
/// agree byte-for-byte.
pub mod errors {
    /// `token_expired` — emitted when the session token aged past its expiry.
    pub const TOKEN_EXPIRED: &str = "token_expired";

    /// `unknown method <m>` — emitted for a method not in the table.
    pub fn unknown_method(method: &str) -> String {
        format!("unknown method {method}")
    }

    /// `capability_denied: <cap>` — emitted when the caller's granted caps do
    /// not include the method's required capability.
    pub fn capability_denied(cap: &str) -> String {
        format!("capability_denied: {cap}")
    }

    /// `allowlist_violation: <basename>` — emitted when a `process.spawn` names
    /// a basename outside the plugin's manifest `subprocess_spawn` allowlist.
    pub fn allowlist_violation(basename: &str) -> String {
        format!("allowlist_violation: {basename}")
    }
}

/// Gate one request. `token_expired` is checked first (matching the Python
/// loop, which re-checks expiry before the method lookup), then the method is
/// resolved, then the dispatch-level capability is enforced.
///
/// `token_is_expired` is computed by the caller from the verified session token
/// and the current clock, so this function stays a pure decision over the wire
/// method name and the token's granted-cap set.
pub fn gate(method_name: &str, token_is_expired: bool, granted_caps: &BTreeSet<String>) -> Gate {
    if token_is_expired {
        return Gate::TokenExpired;
    }
    let Some(method) = Method::from_wire(method_name) else {
        return Gate::UnknownMethod(errors::unknown_method(method_name));
    };
    if let Some(cap) = method.required_cap() {
        if !granted_caps.contains(cap) && !narrower_grant(method, granted_caps) {
            return Gate::CapabilityDenied(errors::capability_denied(cap));
        }
    }
    Gate::Allow(method)
}

/// A grant that admits `method` for part of what it does, the rest refused by
/// its handler: `vision.depth.read` lets a plugin take a depth-kind
/// `vision.request_detection` lease (the handler refuses every other kind
/// without `vision.track.designate`).
fn narrower_grant(method: Method, granted_caps: &BTreeSet<String>) -> bool {
    method == Method::VisionRequestDetection
        && granted_caps.contains(ados_protocol::vision_depth_frame::VISION_DEPTH_READ_CAP)
}

/// Methods in the generated dispatch table that travel HOST -> PLUGIN (the host
/// asks the plugin), not plugin -> host. They carry a required cap in the table
/// (the receiving plugin gates on it), but they are NOT plugin-request methods
/// this host dispatches, so they are absent from the [`Method`] enum by design.
/// The coverage tests subtract them so a genuinely-missing plugin->host method
/// is still caught. Grow this as more host->plugin methods are added.
pub const HOST_TO_PLUGIN_METHODS: &[&str] = &["tool.invoke"];

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn expired_token_short_circuits_before_method_lookup() {
        // Even a known, granted method must report token_expired first.
        let g = gate("ping", true, &caps(&[]));
        assert_eq!(g, Gate::TokenExpired);
    }

    #[test]
    fn unknown_method_produces_the_exact_body() {
        let g = gate("does.not.exist", false, &caps(&[]));
        assert_eq!(
            g,
            Gate::UnknownMethod("unknown method does.not.exist".to_string())
        );
    }

    #[test]
    fn ungated_methods_run_without_any_cap() {
        for m in ["ping", "event.publish", "event.subscribe", "config.get"] {
            assert!(matches!(gate(m, false, &caps(&[])), Gate::Allow(_)));
        }
    }

    #[test]
    fn ungranted_cap_produces_the_exact_capability_denied_body() {
        // mission.read requires the mission.read cap.
        let g = gate("mission.read", false, &caps(&[]));
        assert_eq!(
            g,
            Gate::CapabilityDenied("capability_denied: mission.read".to_string())
        );
    }

    #[test]
    fn granted_cap_allows_the_method() {
        let g = gate("mission.read", false, &caps(&["mission.read"]));
        assert_eq!(g, Gate::Allow(Method::MissionRead));
    }

    #[test]
    fn display_page_set_gates_on_the_display_capability() {
        // Both the page-set and the zone-subscribe methods are refused without
        // the cap, allowed with it.
        for (method, variant) in [
            ("display.page.set", Method::DisplayPageSet),
            ("display.zone.subscribe", Method::DisplayZoneSubscribe),
        ] {
            assert_eq!(
                gate(method, false, &caps(&[])),
                Gate::CapabilityDenied("capability_denied: display.oled.page".to_string())
            );
            assert_eq!(
                gate(method, false, &caps(&["display.oled.page"])),
                Gate::Allow(variant)
            );
        }
    }

    #[test]
    fn gpio_methods_gate_on_the_gpio_output_capability() {
        // Both the digital set and the beep pattern are refused without the
        // GPIO-output cap, allowed with it.
        for (method, variant) in [
            ("gpio.output.set", Method::GpioOutputSet),
            ("gpio.buzzer.beep", Method::GpioBuzzerBeep),
        ] {
            assert_eq!(
                gate(method, false, &caps(&[])),
                Gate::CapabilityDenied("capability_denied: hardware.gpio_out".to_string())
            );
            assert_eq!(
                gate(method, false, &caps(&["hardware.gpio_out"])),
                Gate::Allow(variant)
            );
        }
    }

    #[test]
    fn radio_aux_stream_methods_gate_on_the_aux_stream_capability() {
        // All aux-stream methods (open, close, send, subscribe) are refused
        // without the aux-stream cap, allowed with it. A plugin can never bring
        // up or use an additive radio stream without the operator-granted
        // capability.
        for (method, variant) in [
            ("radio.aux_stream.open", Method::RadioAuxStreamOpen),
            ("radio.aux_stream.close", Method::RadioAuxStreamClose),
            ("radio.aux_stream.send", Method::RadioAuxStreamSend),
            (
                "radio.aux_stream.subscribe",
                Method::RadioAuxStreamSubscribe,
            ),
        ] {
            assert_eq!(
                gate(method, false, &caps(&[])),
                Gate::CapabilityDenied("capability_denied: radio.aux_stream".to_string())
            );
            assert_eq!(
                gate(method, false, &caps(&["radio.aux_stream"])),
                Gate::Allow(variant)
            );
        }
    }

    #[test]
    fn motion_lease_methods_gate_on_flight_motion() {
        for (name, method) in [
            ("flight.lease.acquire", Method::FlightLeaseAcquire),
            ("flight.lease.release", Method::FlightLeaseRelease),
            ("flight.goal.send", Method::FlightGoalSend),
            ("flight.sticks.subscribe", Method::FlightSticksSubscribe),
        ] {
            assert_eq!(
                gate(name, false, &caps(&["flight.guided_setpoint"])),
                Gate::CapabilityDenied("capability_denied: flight.motion".to_string())
            );
            assert_eq!(
                gate(name, false, &caps(&["flight.motion"])),
                Gate::Allow(method)
            );
        }
    }

    #[test]
    fn guided_setpoint_send_gates_on_the_guided_setpoint_capability() {
        // Refused without the cap, allowed with it.
        assert_eq!(
            gate("flight.guided_setpoint.send", false, &caps(&[])),
            Gate::CapabilityDenied("capability_denied: flight.guided_setpoint".to_string())
        );
        assert_eq!(
            gate(
                "flight.guided_setpoint.send",
                false,
                &caps(&["flight.guided_setpoint"])
            ),
            Gate::Allow(Method::GuidedSetpointSend)
        );
    }

    #[test]
    fn video_source_set_gates_on_the_video_source_capability() {
        // Refused without the cap, allowed with it. A driver plugin can never
        // reconfigure the video pipeline's sources without the operator-granted
        // capability.
        assert_eq!(
            gate("video.source.set", false, &caps(&[])),
            Gate::CapabilityDenied("capability_denied: video.source.set".to_string())
        );
        assert_eq!(
            gate("video.source.set", false, &caps(&["video.source.set"])),
            Gate::Allow(Method::VideoSourceSet)
        );
    }

    #[test]
    fn mavlink_tunnel_send_gates_on_the_tunnel_capability() {
        // Refused without the tunnel cap (and the plain mavlink.write does not
        // satisfy it), allowed with it.
        assert_eq!(
            gate("mavlink.tunnel.send", false, &caps(&["mavlink.write"])),
            Gate::CapabilityDenied("capability_denied: mavlink.tunnel".to_string())
        );
        assert_eq!(
            gate("mavlink.tunnel.send", false, &caps(&["mavlink.tunnel"])),
            Gate::Allow(Method::MavlinkTunnelSend)
        );
    }

    #[test]
    fn process_spawn_gate_names_process_spawn_cap() {
        let g = gate("process.spawn", false, &caps(&["mavlink.read"]));
        assert_eq!(
            g,
            Gate::CapabilityDenied("capability_denied: process.spawn".to_string())
        );
    }

    #[test]
    fn camera_control_set_gates_on_the_camera_control_capability() {
        // Refused without the cap (frame read does not satisfy it), allowed
        // with it.
        assert_eq!(
            gate("camera.control.set", false, &caps(&["vision.frame.read"])),
            Gate::CapabilityDenied("capability_denied: camera.control.write".to_string())
        );
        assert_eq!(
            gate(
                "camera.control.set",
                false,
                &caps(&["camera.control.write"])
            ),
            Gate::Allow(Method::CameraControlSet)
        );
    }

    #[test]
    fn enum_matches_generated_table() {
        use ados_protocol::dispatch::DISPATCH_METHODS;

        // 1. Every enum variant round-trips through the wire name and resolves
        //    to a generated row whose required_cap matches. This is the
        //    security-critical direction: a Method present here but absent from
        //    the generated table would gate on None (open) silently — caught.
        for m in Method::ALL {
            let name = m.wire_name();
            assert_eq!(
                Method::from_wire(name),
                Some(*m),
                "wire name {name} does not round-trip to its variant"
            );
            let row = DISPATCH_METHODS
                .iter()
                .find(|r| r.method == name)
                .unwrap_or_else(|| panic!("method {name} missing from the generated table"));
            assert_eq!(
                m.required_cap(),
                row.required_cap,
                "required cap for {name} disagrees with the generated table"
            );
        }

        // 2. Every generated PLUGIN->HOST method is a known enum variant. A
        //    generated row the enum does not cover would be unroutable by the
        //    Rust host. Host->plugin methods (tool.invoke) are excluded — they
        //    carry a cap for the receiving plugin but are not dispatched here.
        for row in DISPATCH_METHODS {
            if HOST_TO_PLUGIN_METHODS.contains(&row.method) {
                continue;
            }
            assert!(
                Method::from_wire(row.method).is_some(),
                "generated method {} has no enum variant",
                row.method
            );
        }

        // 3. Same cardinality (the enum covers exactly the plugin->host rows, so
        //    the generated set minus the host->plugin methods), so neither side
        //    carries an extra row.
        assert_eq!(
            Method::ALL.len(),
            DISPATCH_METHODS.len() - HOST_TO_PLUGIN_METHODS.len()
        );
    }

    #[test]
    fn vision_methods_are_gated_in_the_generated_table() {
        use ados_protocol::dispatch::DISPATCH_METHODS;
        // The exact gap this work closes: the four vision methods must carry a
        // non-None dispatch-level cap so no host (Rust or Python) can route them
        // ungated.
        for (name, cap) in [
            (vision_methods::SUBSCRIBE_FRAMES, "vision.frame.read"),
            (vision_methods::REGISTER_MODEL, "vision.model.register"),
            (vision_methods::INFER, "vision.model.register"),
            (
                vision_methods::PUBLISH_DETECTION,
                "vision.detection.publish",
            ),
            (
                vision_methods::SUBSCRIBE_DETECTIONS,
                "vision.detection.subscribe",
            ),
            (vision_methods::DESIGNATE_TRACK, "vision.track.designate"),
            (vision_methods::REQUEST_DETECTION, "vision.track.designate"),
        ] {
            let row = DISPATCH_METHODS
                .iter()
                .find(|r| r.method == name)
                .expect("vision method present in the generated table");
            assert_eq!(row.required_cap, Some(cap), "gate for {name}");
        }
    }

    #[test]
    fn vision_wire_names_match_the_shared_constants() {
        assert_eq!(
            Method::from_wire(vision_methods::SUBSCRIBE_FRAMES),
            Some(Method::VisionSubscribeFrames)
        );
        assert_eq!(
            Method::from_wire(vision_methods::REGISTER_MODEL),
            Some(Method::VisionRegisterModel)
        );
        assert_eq!(
            Method::from_wire(vision_methods::INFER),
            Some(Method::VisionInfer)
        );
        assert_eq!(
            Method::from_wire(vision_methods::PUBLISH_DETECTION),
            Some(Method::VisionPublishDetection)
        );
    }

    #[test]
    fn vision_methods_gate_on_their_capability() {
        // Each vision method is refused without its cap and allowed with it.
        let g = gate(vision_methods::SUBSCRIBE_FRAMES, false, &caps(&[]));
        assert_eq!(
            g,
            Gate::CapabilityDenied("capability_denied: vision.frame.read".to_string())
        );
        assert_eq!(
            gate(
                vision_methods::SUBSCRIBE_FRAMES,
                false,
                &caps(&["vision.frame.read"])
            ),
            Gate::Allow(Method::VisionSubscribeFrames)
        );

        // register_model and infer share the model-register cap.
        for m in [vision_methods::REGISTER_MODEL, vision_methods::INFER] {
            assert_eq!(
                gate(m, false, &caps(&[])),
                Gate::CapabilityDenied("capability_denied: vision.model.register".to_string())
            );
            assert!(matches!(
                gate(m, false, &caps(&["vision.model.register"])),
                Gate::Allow(_)
            ));
        }

        assert_eq!(
            gate(vision_methods::PUBLISH_DETECTION, false, &caps(&[])),
            Gate::CapabilityDenied("capability_denied: vision.detection.publish".to_string())
        );
        assert_eq!(
            gate(
                vision_methods::PUBLISH_DETECTION,
                false,
                &caps(&["vision.detection.publish"])
            ),
            Gate::Allow(Method::VisionPublishDetection)
        );
    }

    #[test]
    fn follow_me_grant_set_is_sufficient_and_bounded() {
        // The reference click-to-follow plugin's exact agent grant set. Every
        // method it actually calls must be allowed, and the set must NOT reach
        // the guided-setpoint surface: the plugin emits its position targets
        // over plain mavlink.send (the mavlink.write cap), never the
        // higher-privilege flight.guided_setpoint cap it was not granted.
        let granted = caps(&[
            "vision.detection.subscribe",
            "mavlink.read",
            "mavlink.write",
        ]);

        // Allowed with its grants: detection stream, FC telemetry, FC send.
        assert!(matches!(
            gate(vision_methods::SUBSCRIBE_DETECTIONS, false, &granted),
            Gate::Allow(Method::VisionSubscribeDetections)
        ));
        assert!(matches!(
            gate("mavlink.subscribe", false, &granted),
            Gate::Allow(Method::MavlinkSubscribe)
        ));
        assert!(matches!(
            gate("mavlink.send", false, &granted),
            Gate::Allow(Method::MavlinkSend)
        ));

        // Bounded: it cannot reach the guided-setpoint surface even though it
        // holds mavlink.write — the two are distinct caps and the grant set
        // never included the flight one.
        assert_eq!(
            gate("flight.guided_setpoint.send", false, &granted),
            Gate::CapabilityDenied("capability_denied: flight.guided_setpoint".to_string())
        );

        // And a caller with no grant is refused at the same gate.
        assert_eq!(
            gate("mavlink.send", false, &caps(&[])),
            Gate::CapabilityDenied("capability_denied: mavlink.write".to_string())
        );
        assert_eq!(
            gate(vision_methods::SUBSCRIBE_DETECTIONS, false, &caps(&[])),
            Gate::CapabilityDenied("capability_denied: vision.detection.subscribe".to_string())
        );
    }
}
