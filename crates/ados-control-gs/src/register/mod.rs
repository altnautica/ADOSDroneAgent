//! Registration of the ground-station routes into the shared
//! [`Routes`](ados_control_core::routes::table::Routes) builder, which records
//! each one in the native route table. Generic over the front's state type:
//! every handler reads [`AppState`](ados_control_core::state::AppState) through
//! `FromRef`.

pub mod ground_station;
pub mod hid;
