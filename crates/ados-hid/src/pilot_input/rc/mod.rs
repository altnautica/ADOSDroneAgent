//! An EdgeTX/OpenTX radio in USB Joystick (Classic) mode as a ground-station
//! controller: its identity, its 32 channels, the stick conditioning and the
//! switch actions. The rules are `cockpit-spec/rc-transmitter.json`'s, tested
//! against `cockpit-spec/rc-golden.json` like every other port.

mod switches;
#[cfg(test)]
mod tests;

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

pub use switches::{RcAction, RcSwitches, RcTick};

/// The spec file, byte for byte.
pub const RC_JSON: &str =
    include_str!("../../../../../web-shared/src/cockpit-spec/rc-transmitter.json");

/// CH1..CH32: eight axes, then 24 buttons.
pub const RC_CHANNELS: usize = 32;

/// The radio's USB identity.
#[derive(Debug, Clone, Deserialize)]
pub struct RcIdentity {
    pub usb_vendor: u16,
    pub usb_product: u16,
}

/// Which evdev codes carry the channels: `axes[i]` is CH(i+1), `buttons[j]` CH(9+j).
#[derive(Debug, Clone, Deserialize)]
pub struct RcEvdevChannels {
    pub axes: Vec<u16>,
    pub buttons: Vec<u16>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RcChannelSources {
    pub linux_evdev: RcEvdevChannels,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct RcConditioning {
    pub stick_deadband: f32,
    pub throttle_deadband: f32,
    pub switch_on_above: f32,
}

/// The parts of `rc-transmitter.json` the ground station reads.
#[derive(Debug, Clone, Deserialize)]
pub struct RcSpec {
    pub identity: RcIdentity,
    pub channels: RcChannelSources,
    pub conditioning: RcConditioning,
    pub switch_channel_min: u8,
    pub switch_channel_max: u8,
    pub defaults: RcSettings,
}

pub fn rc_spec() -> &'static RcSpec {
    &SPEC
}

static SPEC: LazyLock<RcSpec> = LazyLock::new(|| {
    serde_json::from_str(RC_JSON).expect("cockpit-spec rc-transmitter.json parses")
});

/// Whether a USB vendor/product pair is the radio.
pub fn is_rc_transmitter(vendor: u16, product: u16) -> bool {
    let id = &rc_spec().identity;
    vendor == id.usb_vendor && product == id.usb_product
}

/// Whether a gamepad device id (`usb:{vid:04x}:{pid:04x}:…`) is the radio.
pub fn is_rc_transmitter_id(device_id: &str) -> bool {
    let mut parts = device_id.split(':');
    if parts.next() != Some("usb") {
        return false;
    }
    let mut hex = || parts.next().and_then(|p| u16::from_str_radix(p, 16).ok());
    match (hex(), hex()) {
        (Some(vendor), Some(product)) => is_rc_transmitter(vendor, product),
        _ => false,
    }
}

/// The operator's channel setup: stick order, reversed functions, switch channels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RcSettings {
    pub channel_order: String,
    #[serde(default)]
    pub reverse: Vec<String>,
    pub arm_channel: Option<u8>,
    pub kill_channel: Option<u8>,
    pub rth_channel: Option<u8>,
    pub pause_channel: Option<u8>,
}

impl Default for RcSettings {
    fn default() -> Self {
        rc_spec().defaults.clone()
    }
}

const FUNCTIONS: [char; 4] = ['A', 'E', 'T', 'R'];

impl RcSettings {
    /// The spec's validation rules; the first failing rule's message.
    pub fn validate(&self) -> Result<(), String> {
        let mut order: Vec<char> = self.channel_order.chars().collect();
        order.sort_unstable();
        let mut want = FUNCTIONS.to_vec();
        want.sort_unstable();
        if order != want {
            return Err("channel_order must be a permutation of AETR".into());
        }
        let mut seen = Vec::new();
        for f in &self.reverse {
            let mut chars = f.chars();
            let ok =
                matches!((chars.next(), chars.next()), (Some(c), None) if FUNCTIONS.contains(&c));
            if !ok || seen.contains(&f) {
                return Err("reverse must list distinct functions from AETR".into());
            }
            seen.push(f);
        }
        let spec = rc_spec();
        let mut used = Vec::new();
        for (field, ch) in self.switch_fields() {
            if let Some(n) = ch {
                if !(spec.switch_channel_min..=spec.switch_channel_max).contains(&n) {
                    return Err(format!(
                        "{field} must be null or {}..{}",
                        spec.switch_channel_min, spec.switch_channel_max
                    ));
                }
                used.push(n);
            }
        }
        let count = used.len();
        used.sort_unstable();
        used.dedup();
        if used.len() != count {
            return Err("switch channels must differ".into());
        }
        Ok(())
    }

    fn switch_fields(&self) -> [(&'static str, Option<u8>); 4] {
        [
            ("arm_channel", self.arm_channel),
            ("kill_channel", self.kill_channel),
            ("rth_channel", self.rth_channel),
            ("pause_channel", self.pause_channel),
        ]
    }

    fn reversed(&self, f: char) -> bool {
        self.reverse
            .iter()
            .any(|r| r.len() == 1 && r.starts_with(f))
    }
}

/// CH1..CH32 from the evdev state: axes around their range midpoint, buttons
/// 1 held and -1 released.
pub fn channels_from_raw(raw: &super::pad::RawPad) -> [f32; RC_CHANNELS] {
    let src = &rc_spec().channels.linux_evdev;
    let mut ch = [-1.0f32; RC_CHANNELS];
    for (i, code) in src.axes.iter().enumerate().take(RC_CHANNELS) {
        ch[i] = raw.abs.get(code).map_or(0.0, |a| super::pad::centred(*a));
    }
    let first = src.axes.len();
    for (j, code) in src.buttons.iter().enumerate() {
        if let Some(slot) = ch.get_mut(first + j) {
            *slot = if raw.keys.contains(code) { 1.0 } else { -1.0 };
        }
    }
    ch
}

fn deadband(v: f32, d: f32) -> f32 {
    let a = v.abs();
    if a <= d {
        return 0.0;
    }
    (v.signum() * (a - d) / (1.0 - d)).clamp(-1.0, 1.0)
}

/// `[roll, pitch, thr, yaw]` from the channels: + right, forward, climb, clockwise.
pub fn rc_axes(ch: &[f32; RC_CHANNELS], s: &RcSettings) -> [f32; 4] {
    let c = rc_spec().conditioning;
    FUNCTIONS.map(|f| {
        let raw = s
            .channel_order
            .chars()
            .position(|o| o == f)
            .map_or(0.0, |i| ch[i]);
        let v = if s.reversed(f) { -raw } else { raw };
        let d = if f == 'T' {
            c.throttle_deadband
        } else {
            c.stick_deadband
        };
        deadband(v, d)
    })
}
