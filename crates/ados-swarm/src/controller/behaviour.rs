//! The behaviour layers: who is a member, which table they fly, and the raw
//! command before the safety layer.
//!
//! # One table, or none
//!
//! Each vehicle works out its own table. If two of a group use different ones -
//! a shape written to two of three aircraft, a member one of them does not hear -
//! the offsets no longer cancel and the group flies off at their mean, spacing
//! intact and no alarm raised. So every vehicle beacons its
//! [`table_hash`], and one that hears a member on another table
//! holds until they agree. A change therefore takes effect in two steps by
//! construction: everybody holds as the first switches, and moves once all have.
//!
//! # The slot set
//!
//! A directive names its slots, and the table is built from exactly those,
//! whoever is heard. Without one the set is this vehicle and every airborne
//! neighbour in the same behaviour, a silent one included: its place stays empty
//! instead of somebody being sent through the spot it may still hold.

use std::time::Instant;

use super::{OperatorDirective, OwnState, SwarmController, SwarmMode};
use super::{OPERATOR_DIRECTIVE_TTL, OPERATOR_GAIN};
use crate::fleet::{GeoPoint, SlotSet};
use crate::flocking;
use crate::formation::{self, table_hash, Formation, FormationName, FORMATION_GAIN};
use crate::geo::{GeoOrigin, Ned};
use crate::precedence::ModePrecedence;
use crate::setpoint::MAX_COMMAND_SPEED_MPS;

/// The active layer and its raw command.
pub(super) struct Behaviour {
    pub(super) level: ModePrecedence,
    pub(super) command: Ned,
    /// The command stands even at zero: a layer that wants the vehicle still
    /// says so, rather than leaving it on its last velocity.
    pub(super) driving: bool,
}

/// What this vehicle takes part in now. `Hold` is a directive to stay still.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Plan {
    mode: SwarmMode,
    formation: FormationName,
    spacing_m: f64,
    slots: SlotSet,
    epoch: u32,
}

/// The formation table and the plan it was built from.
#[derive(Debug)]
pub(super) struct Table {
    plan: Option<Plan>,
    formation: Formation,
    hash: u32,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            plan: None,
            formation: Formation::built_in(FormationName::Line, &[], 0.0),
            hash: 0,
        }
    }
}

impl Table {
    pub(super) fn formation(&self) -> &Formation {
        &self.formation
    }

    /// Rebuild for `plan` when it changed, and return its hash.
    fn build(&mut self, plan: Plan) -> u32 {
        if self.plan != Some(plan) {
            let slots: Vec<u8> = plan.slots.iter().collect();
            self.formation = Formation::built_in(plan.formation, &slots, plan.spacing_m);
            self.hash = table_hash(
                plan.mode,
                plan.formation,
                plan.spacing_m,
                plan.slots,
                plan.epoch,
            );
            self.plan = Some(plan);
        }
        self.hash
    }
}

impl SwarmController {
    /// The active behaviour layer and its raw command, before the safety layer.
    pub(super) fn behaviour(
        &mut self,
        own: &OwnState,
        origin: &GeoOrigin,
        now: Instant,
    ) -> Behaviour {
        if let Some((directive, issued)) = self.operator {
            if now.saturating_duration_since(issued) < OPERATOR_DIRECTIVE_TTL {
                let command = match directive {
                    OperatorDirective::Goto {
                        lat_deg,
                        lon_deg,
                        alt_msl_m,
                    } => origin
                        .to_ned(lat_deg, lon_deg, alt_msl_m)
                        .scale(OPERATOR_GAIN)
                        .clamp_norm(MAX_COMMAND_SPEED_MPS),
                    OperatorDirective::Hold => Ned::ZERO,
                };
                return Behaviour {
                    level: ModePrecedence::Operator,
                    command,
                    driving: true,
                };
            }
        }
        let still = |driving| Behaviour {
            level: ModePrecedence::Hold,
            command: Ned::ZERO,
            driving,
        };
        // A vehicle its flight controller does not let this layer fly takes part
        // in nothing, so nobody follows it either.
        let Some((plan, goal)) = own.guided.then(|| self.plan(own)).flatten() else {
            return still(false);
        };
        if plan.mode == SwarmMode::Hold {
            return still(true);
        }
        let hash = self.table.build(plan);
        self.membership = (plan.mode, hash);
        self.members.clear();
        for n in &self.neighbors {
            if n.airborne
                && !n.is_ghost()
                && n.behaviour == plan.mode
                && plan.slots.contains(n.slot)
            {
                if n.table_hash != hash {
                    return still(true);
                }
                self.members.push(*n);
            }
        }
        let goal = goal.map(|g| g.from_origin(origin));
        match plan.mode {
            SwarmMode::Formation => formation::command(
                &self.table.formation,
                own.slot,
                &self.members,
                goal,
                FORMATION_GAIN,
                MAX_COMMAND_SPEED_MPS,
            )
            .map_or(still(true), |command| Behaviour {
                level: ModePrecedence::Formation,
                command,
                driving: true,
            }),
            SwarmMode::Flocking => Behaviour {
                level: ModePrecedence::Flocking,
                command: flocking::command(
                    Ned::new(own.vn, own.ve, own.vd),
                    goal,
                    &self.neighbors,
                    &self.members,
                    &self.flock,
                    MAX_COMMAND_SPEED_MPS,
                ),
                driving: true,
            },
            SwarmMode::Hold => still(true),
        }
    }

    /// The behaviour to take part in and where the group goes: the directive in
    /// force when there is one, else the configured mode. `None` for none, which
    /// is also what a directive that leaves this slot out means.
    fn plan(&self, own: &OwnState) -> Option<(Plan, Option<GeoPoint>)> {
        if let Some((epoch, d)) = self.orders.directive {
            let takes_part = self.motion_allowed && d.slots.contains(own.slot);
            let plan = Plan {
                mode: d.mode,
                formation: d.formation,
                spacing_m: d.spacing_m,
                slots: d.slots,
                epoch,
            };
            return takes_part.then_some((plan, d.goal));
        }
        if self.mode == SwarmMode::Hold {
            return None;
        }
        let mut slots = SlotSet::default();
        slots.insert(own.slot);
        for n in &self.neighbors {
            if n.airborne && n.behaviour == self.mode {
                slots.insert(n.slot);
            }
        }
        let plan = Plan {
            mode: self.mode,
            formation: self.formation_name,
            spacing_m: self.spacing_m,
            slots,
            epoch: 0,
        };
        Some((plan, None))
    }
}
