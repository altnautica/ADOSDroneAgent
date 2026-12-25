//! Which USB pad is an EdgeTX/OpenTX radio in joystick mode, by the identity in
//! `cockpit-spec/rc-transmitter.json`.

use std::sync::LazyLock;

use serde::Deserialize;

#[derive(Deserialize)]
struct Spec {
    identity: Identity,
}

#[derive(Deserialize)]
struct Identity {
    usb_vendor: u16,
    usb_product: u16,
}

static IDENTITY: LazyLock<Identity> = LazyLock::new(|| {
    let spec: Spec = serde_json::from_str(include_str!(
        "../../../web-shared/src/cockpit-spec/rc-transmitter.json"
    ))
    .expect("cockpit-spec rc-transmitter.json parses");
    spec.identity
});

/// Whether a USB vendor/product pair is the radio.
pub fn is_rc_transmitter(vendor: u16, product: u16) -> bool {
    vendor == IDENTITY.usb_vendor && product == IDENTITY.usb_product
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc_transmitter_ids() {
        assert!(is_rc_transmitter(0x1209, 0x4f54));
        assert!(is_rc_transmitter_id("usb:1209:4f54:event5"));
        assert!(!is_rc_transmitter_id("usb:054c:09cc:event3"));
        assert!(!is_rc_transmitter_id("garbage"));
        assert!(!is_rc_transmitter_id("usb:1209"));
    }
}
