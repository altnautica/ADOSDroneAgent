//! The flight-control slice of the host services: guided and attitude
//! setpoints, and the pilot's motion lease.

use std::future::Future;

use rmpv::Value;

use super::{HostError, HostResult};

/// Flight-control host services, a supertrait of
/// [`HostServices`](super::HostServices).
pub trait FlightServices: Send + Sync + 'static {
    /// Send one guided-mode position/velocity setpoint to the flight controller.
    /// The host validates the request (finite numbers on every active axis, a
    /// sane type mask, a coordinate frame valid for the message kind), builds the
    /// single `SET_POSITION_TARGET` MAVLink frame, and writes it to the MAVLink
    /// socket the router forwards to the FC. Fully gated at the dispatch level on
    /// the guided-setpoint capability, so it does not see the caller's caps.
    ///
    /// This is a single-shot send: the host does not own any flight mode or
    /// schedule. To hold a commanded velocity the caller must re-send well above
    /// the autopilot's setpoint-timeout rate (the autopilot brakes a few seconds
    /// after the last setpoint), and must itself have placed the vehicle in its
    /// guided mode.
    fn guided_setpoint_send(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Send one `SET_ATTITUDE_TARGET` setpoint (an attitude quaternion and/or
    /// body rates, plus collective thrust) to the flight controller via the
    /// scoped attitude sender. Like [`Self::guided_setpoint_send`] this is a
    /// single-shot send: the host owns no flight mode or schedule, so the caller
    /// must re-send above the autopilot's setpoint-timeout rate and must itself
    /// have placed the vehicle in a mode that accepts offboard attitude (e.g.
    /// GUIDED). `thrust` is collective thrust, required unless the type mask
    /// ignores throttle, and goes out unchanged; a flight controller that would
    /// read it as a climb rate (ArduCopter with `GUID_OPTIONS` bit 3 clear,
    /// ArduSub) or whose reading is unknown answers `sent: false`.
    fn rate_setpoint_send(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Ask the pilot for its single motion lease (`{kind, skill_id}`); the host
    /// stamps the caller as the holder. Gated on `flight.motion`.
    fn flight_lease_acquire(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> impl Future<Output = Result<HostResult, HostError>> + Send;

    /// Give the motion lease back (`{lease_id}`). Gated on `flight.motion`.
    fn flight_lease_release(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Send the pilot one goal under the caller's lease (`{lease_id, goal}`).
    /// Gated on `flight.motion`.
    fn flight_goal_send(&self, plugin_id: &str, args: &Value) -> Result<HostResult, HostError>;

    /// Ask for the operator's shaped sticks as `flight.sticks` events while the
    /// caller holds the lease. Gated on `flight.motion`.
    fn flight_sticks_subscribe(
        &self,
        plugin_id: &str,
        args: &Value,
    ) -> Result<HostResult, HostError>;
}
