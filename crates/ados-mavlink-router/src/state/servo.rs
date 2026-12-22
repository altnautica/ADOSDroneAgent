//! The output channels the FC drives (SERVO_OUTPUT_RAW).

use std::time::Instant;

use serde_json::{json, Value};

use super::VehicleState;

/// The most output ports the snapshot tracks. ArduPilot sends outputs 17 to 32
/// as port 1 and PX4 its AUX outputs; the cap bounds what a misbehaving stream
/// can make the snapshot grow to.
const MAX_PORTS: u8 = 4;

/// One output port's last report.
#[derive(Debug, Clone, PartialEq)]
pub struct ServoPort {
    pub port: u8,
    /// Pulse widths in microseconds, 0 for an output that is not driven.
    pub pwm_us: [u16; 16],
    pub at: Instant,
}

/// Every output port the FC reports, by port number.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServoOutputs(Vec<ServoPort>);

impl ServoOutputs {
    /// Read a whole SERVO_OUTPUT_RAW payload. The dialect decodes only outputs
    /// 1 to 8; 9 to 16 are extension fields after the port. MAVLink 2 truncates
    /// trailing zero bytes, so the payload is read zero-padded.
    fn on_payload(&mut self, payload: &[u8], now: Instant) {
        let byte = |at: usize| payload.get(at).copied().unwrap_or(0);
        let port = byte(20);
        if port >= MAX_PORTS {
            return;
        }
        let reading = ServoPort {
            port,
            pwm_us: std::array::from_fn(|i| {
                let at = if i < 8 { 4 + 2 * i } else { 21 + 2 * (i - 8) };
                u16::from_le_bytes([byte(at), byte(at + 1)])
            }),
            at: now,
        };
        match self.0.binary_search_by_key(&port, |p| p.port) {
            Ok(i) => self.0[i] = reading,
            Err(i) => self.0.insert(i, reading),
        }
    }

    /// `[{port, pwm_us, age_ms}]`, one entry per port. `pwm_us` ends at the
    /// last driven output, and an output that is not driven is `null`.
    pub(super) fn to_wire(&self, now: Instant) -> Vec<Value> {
        self.0
            .iter()
            .map(|p| {
                let driven = p
                    .pwm_us
                    .iter()
                    .rposition(|us| *us != 0)
                    .map_or(0, |i| i + 1);
                let pwm_us: Vec<Option<u16>> = p.pwm_us[..driven]
                    .iter()
                    .map(|us| (*us != 0).then_some(*us))
                    .collect();
                json!({
                    "port": p.port,
                    "pwm_us": pwm_us,
                    "age_ms": now.saturating_duration_since(p.at).as_millis() as u64,
                })
            })
            .collect()
    }
}

impl VehicleState {
    /// Apply the payload of a SERVO_OUTPUT_RAW frame.
    pub fn on_servo_payload(&mut self, payload: &[u8]) {
        self.servo_outputs.on_payload(payload, self.clock.now());
    }
}
