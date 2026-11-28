//! The flight domain of the agent's HTTP front (`ados-control`): the text
//! command executor, the FC parameter reads and writes, the command-authority
//! stream, the navigation surface, the flight-controller setup wizards, the
//! gimbal rate pad, the vehicle's MAVLink camera and the vision model cache
//! routes ([`routes`]), their registration into the shared native route table
//! ([`register`]), the AR scene producer that feeds the nav hub ([`ar`]), and
//! the vision model cache itself ([`vision_models`]).
//!
//! The handlers read [`AppState`](ados_control_core::state::AppState),
//! [`CameraState`](routes::camera_mavlink::CameraState) and
//! [`VisionModelsState`](routes::vision_models::VisionModelsState) through
//! axum's `FromRef`, so the front composes them over its own state type.

pub mod ar;
pub mod register;
pub mod routes;
pub mod vision_models;
