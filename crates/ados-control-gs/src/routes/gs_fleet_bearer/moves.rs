//! Carrying out what the balance of the airtime asks for.

use std::sync::Arc;
use std::time::Instant;

use ados_control_core::state::AppState;

use super::balance::Order;
use crate::routes::gs_fleet_members::actions::MoveResult;
use crate::routes::gs_fleet_members::{registered, FleetControl};
use crate::routes::gs_radio_group::{move_to_group, AskedBy};

/// Carry out `order`; a change of radio group on its own task, since it takes
/// seconds.
pub fn start(state: &AppState, control: &Arc<FleetControl>, order: Order) {
    tracing::info!(?order, "fleet_balance_move");
    match order {
        Order::ToRadio { device_id, ap } => control.bearers.lock().park(&device_id, &ap),
        Order::ToWifi { device_id } => control.bearers.lock().unpark(&device_id),
        Order::Regroup { device_id, group } => {
            let (state, control) = (state.clone(), Arc::clone(control));
            tokio::spawn(async move {
                let answer = match registered(&device_id) {
                    Some(slot) => move_to_group(&state, &slot, &group, AskedBy::Balancer).await,
                    None => MoveResult::stays("no longer registered"),
                };
                if let Some(reason) = &answer.reason {
                    tracing::info!(%device_id, group, %reason, "fleet_balance_drone_stays");
                }
                let mut balancer = control.balancer.lock();
                balancer.regrouped(&device_id, answer.moved, Instant::now());
            });
        }
    }
}
