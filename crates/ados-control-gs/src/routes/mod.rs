//! The ground-station route modules. Registration lives in
//! [`crate::register`]; most of these routes sit behind the shared profile
//! gate ([`ados_control_core::routes::gate::require_ground_station`]).
//!
//! A handler answers [`wire::Reply<T>`]: `T` is the body type the route table
//! records for the generated clients, and the error arm is the finished
//! `{"detail": ...}` response.

// The error arm is the finished error response, built once and handed to axum;
// boxing it would only add an allocation.
#![allow(clippy::result_large_err)]

pub mod ground_station_uplink;
pub mod gs_bluetooth;
pub mod gs_camera_write;
pub mod gs_cmd;
pub mod gs_crsf;
pub mod gs_factory_reset;
pub mod gs_fleet_bearer;
pub mod gs_fleet_detections;
pub mod gs_fleet_enroll;
pub mod gs_fleet_focus;
pub mod gs_fleet_join;
pub mod gs_fleet_members;
pub mod gs_fleet_quality;
pub mod gs_fleet_select;
pub mod gs_fleet_slot;
pub mod gs_gamepad_write;
pub mod gs_input_native;
pub mod gs_input_read;
pub mod gs_mesh;
pub mod gs_mesh_write;
pub mod gs_network;
pub mod gs_network_write;
pub mod gs_pairing;
pub mod gs_pic;
pub mod gs_radio_group;
pub mod gs_recording;
pub mod gs_recording_list;
pub mod gs_relay_proxy;
pub mod gs_relayed_status;
pub mod gs_status;
pub mod gs_tiles;
pub mod gs_tunnel_config;
pub mod gs_ui_read;
pub mod gs_ui_write;
pub mod gs_wfb_invite;
pub mod gs_wfb_pair;
pub mod gs_wfb_write;
pub mod gs_ws;
pub mod wire;
