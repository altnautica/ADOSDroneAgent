//! Why a join was turned down, and how the drone is told.

use std::net::Ipv4Addr;

use ados_protocol::fleet_join::{
    JoinRefusal, E_ADDRESS_IN_USE, E_DEVICE_ID_IN_USE, E_DRONE_IN_FLIGHT, E_DRONE_REGISTERED,
    E_FLEET_FULL, E_JOIN_BUSY, E_JOIN_CHALLENGE, E_JOIN_SEAL, E_JOIN_TOKEN,
};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

/// Why a join was turned down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The caller is neither on this station's hotspot nor on its router.
    NotOnFleetNetwork,
    /// The caller was refused too often this minute.
    TooMany,
    /// A field cannot be used, by name.
    Field(&'static str),
    /// Neither the token nor the drone's key admits it.
    Token(&'static str),
    /// No slot is free, and why.
    FleetFull(String),
    /// A drone with the same device id is connected from this other address.
    InUse(Ipv4Addr),
    /// The device id is registered and the caller cannot prove it is that drone.
    Registered {
        /// What the operator knows the registered drone by.
        name: String,
        device_id: String,
        /// Whether the caller's join file would not admit it even with the
        /// registered drone gone.
        needs_file: bool,
    },
    /// The relay secret proves it, but the drone it proves may be flying.
    InFlight,
    /// Another drone, known by this name, is connected at the caller's address.
    AddressInUse(String),
    /// The join is sealed to another key, or is damaged.
    Seal,
    /// The join answers no live challenge, or names another address than it
    /// comes from.
    Challenge,
    /// The registry, the invite or the key could not be written.
    Store,
}

impl Refusal {
    pub fn status(&self) -> StatusCode {
        match self {
            Self::NotOnFleetNetwork => StatusCode::FORBIDDEN,
            Self::TooMany => StatusCode::TOO_MANY_REQUESTS,
            Self::Field(_) => StatusCode::BAD_REQUEST,
            Self::Token(_) | Self::Seal | Self::Challenge => StatusCode::UNAUTHORIZED,
            Self::FleetFull(_)
            | Self::InUse(_)
            | Self::Registered { .. }
            | Self::InFlight
            | Self::AddressInUse(_) => StatusCode::CONFLICT,
            Self::Store => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn body(&self) -> JoinRefusal {
        let (error, detail) = match self {
            Self::NotOnFleetNetwork => (
                "E_NOT_ON_FLEET_NETWORK",
                "A drone joins the fleet over the ground station's hotspot or its router."
                    .to_string(),
            ),
            Self::TooMany => (
                E_JOIN_BUSY,
                "Too many refused joins from this address. Wait a minute.".to_string(),
            ),
            Self::Field(name) => (
                "E_JOIN_REQUEST",
                format!("The join request's {name} cannot be used."),
            ),
            Self::Token(detail) => (E_JOIN_TOKEN, (*detail).to_string()),
            Self::FleetFull(why) => (E_FLEET_FULL, why.clone()),
            Self::InUse(addr) => (
                E_DEVICE_ID_IN_USE,
                format!(
                    "Another drone with the same device id is connected from {addr} right now. \
                     This drone's SD card was probably copied from that one. Restart this drone; \
                     if that does not help, install its card afresh."
                ),
            ),
            Self::Registered {
                name,
                device_id,
                needs_file,
            } => (
                E_DRONE_REGISTERED,
                format!(
                    "A drone with this device id is already in the fleet as {name}, and this one \
                     cannot prove it is that drone. If its card was installed afresh, run: \
                     ados fleet remove {device_id} --force on the ground station{}",
                    if *needs_file {
                        ", then copy a new join file to the drone."
                    } else {
                        ". The drone then joins by itself."
                    }
                ),
            ),
            Self::InFlight => (
                E_DRONE_IN_FLIGHT,
                "This drone is heard on the radio and not known to be disarmed. It joins by \
                 itself once it is on the ground and disarmed."
                    .to_string(),
            ),
            Self::AddressInUse(name) => (
                E_ADDRESS_IN_USE,
                format!(
                    "The drone {name} is connected at this drone's address right now. \
                     Restart this drone so that it gets an address of its own."
                ),
            ),
            Self::Seal => (
                E_JOIN_SEAL,
                "This join was not made for this ground station.".to_string(),
            ),
            Self::Challenge => (
                E_JOIN_CHALLENGE,
                "This join came too late or from another address. Ask again.".to_string(),
            ),
            Self::Store => (
                "E_FLEET_PERSIST_FAILED",
                "The ground station could not save the registration.".to_string(),
            ),
        };
        JoinRefusal {
            error: error.to_string(),
            detail,
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.status(), Json(self.body())).into_response()
    }
}
