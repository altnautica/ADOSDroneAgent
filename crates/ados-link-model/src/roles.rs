//! The units that carry the link, and which of them each ground-station mesh
//! role owns.
//!
//! The role unit sets come from the unit table's `roles` column
//! (`ados_protocol::units`), the same column the supervisor's role gates are
//! built from. The supervisor's transitions, the ground data plane and the role
//! routes all read them here.

use ados_protocol::units::{role_unit_count, role_unit_names};

/// Agent-managed normal-operation wfb TX unit (drone profile).
pub const ADOS_WFB_DRONE_UNIT: &str = "ados-wfb.service";
/// Agent-managed normal-operation wfb RX unit (gs profile).
pub const ADOS_WFB_GS_UNIT: &str = "ados-wfb-rx.service";
/// The swarm state bus. Its beacon key derives from `/etc/drone.key`, which a
/// bind rewrites, so it is restarted with the radio after every bind attempt.
pub const ADOS_SWARMBUS_UNIT: &str = "ados-swarmbus.service";

/// The ground-station mesh roles, in advertised order. The one definition every
/// role consumer reads (the transition, the boot apply, the REST role routes).
pub const VALID_ROLES: [&str; 3] = ["direct", "relay", "receiver"];

static DIRECT_UNITS: [&str; role_unit_count(Some("direct"))] = role_unit_names(Some("direct"));
static RELAY_UNITS: [&str; role_unit_count(Some("relay"))] = role_unit_names(Some("relay"));
static RECEIVER_UNITS: [&str; role_unit_count(Some("receiver"))] =
    role_unit_names(Some("receiver"));

/// The units `role` owns, in start order (the unit table's `roles` column, in
/// table order). The direct role owns the single-node receive plane; relay and
/// receiver bring up batman before the WFB plane that binds to its interface.
/// Any other value reads as direct, like the sentinel.
pub fn role_units(role: &str) -> &'static [&'static str] {
    match role {
        "relay" => &RELAY_UNITS,
        "receiver" => &RECEIVER_UNITS,
        _ => &DIRECT_UNITS,
    }
}

/// The WFB plane `role` owns: the last unit of its set, the one whose receive
/// chain reads the radio key.
pub fn role_plane(role: &str) -> &'static str {
    let units = role_units(role);
    units[units.len() - 1]
}

/// Every role-owned unit: the union of the role unit sets.
pub const ALL_ROLE_UNITS: [&str; role_unit_count(None)] = role_unit_names(None);

/// The registry row name of a role unit (the unit name without `.service`).
pub fn service_name(unit: &str) -> &str {
    unit.trim_end_matches(".service")
}
