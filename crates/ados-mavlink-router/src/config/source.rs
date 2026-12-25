//! Which flight-controller source the config names: the operator's
//! `mavlink.source` and the target it uses.

use super::MavlinkConfig;

/// The source a `serial_port` value names when `mavlink.source` is not set:
/// `auto` when empty, `udp`/`tcp` for a network connection string, else
/// `serial`.
pub(super) fn infer_source(serial_port: &str) -> &'static str {
    let port = serial_port.trim();
    match port.split_once(':') {
        Some(("tcp", _)) => "tcp",
        Some(("udp" | "udpin" | "udpout", _)) => "udp",
        _ if port.is_empty() => "auto",
        _ => "serial",
    }
}

impl MavlinkConfig {
    /// The flight-controller transport class: `auto`, `serial`, `udp` or
    /// `tcp`. An unset or unknown `source` is inferred from `serial_port`.
    pub fn source_class(&self) -> &'static str {
        match self.source.trim().to_ascii_lowercase().as_str() {
            "serial" => "serial",
            "udp" => "udp",
            "tcp" => "tcp",
            "auto" => "auto",
            _ => infer_source(&self.serial_port),
        }
    }

    /// The configured target the router opens: the device path or connection
    /// string in `serial_port`, or empty when the router finds the flight
    /// controller itself. `source: auto` never uses a `serial_port` left over
    /// from an earlier choice.
    pub fn fc_target(&self) -> &str {
        if self.source_class() == "auto" {
            ""
        } else {
            self.serial_port.trim()
        }
    }
}
