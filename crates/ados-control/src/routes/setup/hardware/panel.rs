//! Whether the panel display.conf describes is bound by the kernel.
//!
//! The overlay the installer writes binds it at the next boot, and on whichever
//! framebuffer is free: with no HDMI output the panel takes `fb0`. So every
//! framebuffer is looked at, not only the configured one.

use std::path::Path;

use crate::routes::lcd::{display_conf, DEFAULT_PANEL_DRIVER};
use crate::routes::setup::detect::host::{names, trimmed, Host};

/// The kernel drivers of SPI panels.
const PANEL_DRIVERS: [&str; 9] = [
    "fb_ili9486",
    "fb_ili9341",
    "fb_ili9340",
    "fb_st7789v",
    "fb_st7735r",
    "fb_hx8347d",
    "fb_hx8353d",
    "fb_pcd8544",
    "fb_ssd1351",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Panel {
    /// No panel was set up, or the operator chose none.
    NotConfigured,
    /// Set up as `id`, but no panel driver is bound. `expected` is where it
    /// should be.
    NotBound { id: String, expected: String },
    Bound {
        id: String,
        /// Where and how: device, driver, resolution, rotation, touch.
        detail: String,
    },
}

/// Read the panel's state from `conf` and the kernel.
pub fn read(host: &Host, conf: &Path) -> Panel {
    let Some(conf) = display_conf(conf) else {
        return Panel::NotConfigured;
    };
    let get = |key: &str, default: &str| {
        conf.get(key)
            .filter(|v| !v.is_empty())
            .map_or(default, String::as_str)
            .to_string()
    };
    let id = get("display_id", "?");
    if id == "none" {
        return Panel::NotConfigured;
    }
    let driver = get("framebuffer_name_expected", DEFAULT_PANEL_DRIVER);
    let bound: Vec<(String, String)> = names(&host.dev)
        .into_iter()
        .filter(|n| {
            let index = n.strip_prefix("fb").unwrap_or("");
            !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit())
        })
        .filter_map(|fb| {
            let name = trimmed(&host.sys.join("class/graphics").join(&fb).join("name"))?;
            Some((fb, name))
        })
        .collect();
    // The expected driver first, else any panel driver.
    let found = bound
        .iter()
        .find(|(_, name)| name.contains(&driver))
        .or_else(|| {
            bound
                .iter()
                .rfind(|(_, name)| PANEL_DRIVERS.contains(&name.as_str()))
        });
    let Some((fb, name)) = found else {
        let expected = get("framebuffer_path", "/dev/fb*");
        return Panel::NotBound { id, expected };
    };
    let touch = if get("has_touch", "false").eq_ignore_ascii_case("true") {
        " + touch"
    } else {
        ""
    };
    let (size, rotation) = (get("resolution", "?"), get("rotation", "0"));
    let detail = format!("{id} on /dev/{fb} ({name}, {size}, rotation {rotation}{touch}).");
    Panel::Bound { id, detail }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::setup::detect::host::tests::{empty, put};

    const CONF: &str = "display_id=waveshare35a\nframebuffer_name_expected=fb_ili9486\n\
        framebuffer_path=/dev/fb1\nresolution=480x320\nrotation=90\nhas_touch=true\n";

    fn fb(host: &Host, name: &str, driver: &str) {
        put(host.dev.join(name), "");
        put(
            host.sys.join("class/graphics").join(name).join("name"),
            driver,
        );
    }

    fn state(host: &Host, conf: &str) -> Panel {
        let path = host.proc.join("display.conf");
        std::fs::write(&path, conf).unwrap();
        read(host, &path)
    }

    #[test]
    fn a_panel_is_found_on_whichever_framebuffer_it_took() {
        for node in ["fb1", "fb0"] {
            let (_dir, host) = empty();
            fb(&host, node, "fb_ili9486\n");
            let detail =
                format!("waveshare35a on /dev/{node} (fb_ili9486, 480x320, rotation 90 + touch).");
            let id = "waveshare35a".to_string();
            assert_eq!(state(&host, CONF), Panel::Bound { id, detail });
        }
    }

    #[test]
    fn a_panel_the_kernel_has_not_bound_says_where_it_should_be() {
        let (_dir, host) = empty();
        fb(&host, "fb0", "bcm2708_fb\n");
        put(host.dev.join("fbdev0"), "");
        let expected = Panel::NotBound {
            id: "waveshare35a".into(),
            expected: "/dev/fb1".into(),
        };
        assert_eq!(state(&host, CONF), expected);
    }

    #[test]
    fn no_configuration_is_no_panel() {
        let (_dir, host) = empty();
        fb(&host, "fb1", "fb_ili9486\n");
        let panel = read(&host, &host.proc.join("display.conf"));
        assert_eq!(panel, Panel::NotConfigured);
        // What skipping the step writes.
        assert_eq!(state(&host, "display_id=none\n"), Panel::NotConfigured);
    }
}
