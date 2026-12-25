//! The bodies of the crate's binaries, one module per binary.

pub mod display;
pub mod display_probe;
pub mod oled_i2c;

pub use display::run as run_display;
pub use display_probe::run as run_display_probe;
pub use oled_i2c::run as run_oled_i2c;
