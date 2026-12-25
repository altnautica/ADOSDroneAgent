//! Peripherals, seen two ways.
//!
//! - `GET /api/peripherals` and `POST /api/peripherals/scan`: a fresh hardware
//!   scan, one entry per USB device, camera and cellular modem ([`scan`]).
//! - `/api/v1/peripherals/*`: the registered peripherals ([`registered`]),
//!   from the manifests under `<etc>/peripherals/`, each with whether its
//!   device is connected now.

mod i2c;
mod manifest;
pub mod modem;
pub mod registered;
mod registry;
pub mod scan;
pub mod usb;

pub(crate) use i2c::answers as i2c_answers;
