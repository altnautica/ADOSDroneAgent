//! The adapters of a plan that its processes run on, for the desk and for the
//! groups document.

use ados_link_model::config::AdapterRole;
use ados_protocol::radio_groups::GroupAdapter;
use ados_radio::adapter::{AdapterPlan, DetectedAdapter};

pub(super) fn carries_link(role: AdapterRole) -> bool {
    role.receives() || role == AdapterRole::Tx
}

/// The adapters of `plan` that its processes run on.
pub(super) fn on_the_link(plan: &AdapterPlan) -> Vec<DetectedAdapter> {
    let ifaces = plan.radio_ifaces();
    plan.adapters()
        .iter()
        .filter(|a| ifaces.iter().any(|i| i == a.ifname()))
        .map(|a| a.adapter.clone())
        .collect()
}

/// `plan` as the document shows it, with the roles its processes have.
pub(super) fn shown(plan: &AdapterPlan) -> Vec<GroupAdapter> {
    let rx = plan.rx_ifaces();
    plan.adapters()
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            let role = match (plan.is_tx(i), rx.iter().any(|r| r == a.ifname())) {
                (true, true) => "rxtx",
                (true, false) => "tx",
                (false, true) => "rx",
                (false, false) => return None,
            };
            Some(GroupAdapter {
                id: a
                    .adapter
                    .usb_path
                    .clone()
                    .unwrap_or_else(|| a.ifname().to_owned()),
                role: role.to_owned(),
                up: true,
            })
        })
        .collect()
}
