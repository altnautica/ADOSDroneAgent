//! What sysfs and `iw` say about one network interface: whether it is wireless,
//! its driver, wiphy and modes, and the USB device behind it.
//!
//! The parent-walks and the `iw` parser are pure, so a fixture tree exercises
//! them without a real SBC. `detect` classifies on these facts.

#[cfg(target_os = "linux")]
pub(super) async fn is_wireless(iface: &str) -> bool {
    tokio::fs::metadata(format!("/sys/class/net/{}/wireless", iface))
        .await
        .is_ok()
        || tokio::fs::metadata(format!("/sys/class/net/{}/phy80211", iface))
            .await
            .is_ok()
}

#[cfg(target_os = "linux")]
pub(super) async fn driver_name(iface: &str) -> String {
    // /sys/class/net/<if>/device/driver -> symlink ending with driver name.
    let link = format!("/sys/class/net/{}/device/driver", iface);
    tokio::fs::read_link(&link)
        .await
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
        .unwrap_or_default()
}

/// Read the wiphy name (e.g. `"phy0"`) bound to an interface from
/// `/sys/class/net/<if>/phy80211/name`, or `None` when absent.
#[cfg(target_os = "linux")]
pub(super) async fn phy_for_iface(iface: &str) -> Option<String> {
    let path = format!("/sys/class/net/{}/phy80211/name", iface);
    tokio::fs::read_to_string(&path)
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The supported interface modes (e.g. `monitor`, `managed`) a wiphy advertises,
/// parsed out of `iw phy <phy> info`. Empty when the phy is unknown or `iw`
/// cannot be run.
#[cfg(target_os = "linux")]
pub(super) async fn supported_modes(phy: &str) -> Vec<String> {
    if phy.is_empty() {
        return Vec::new();
    }
    match super::run_cmd_output("iw", &["phy", phy, "info"]).await {
        Ok(out) => parse_supported_modes(&out),
        Err(()) => Vec::new(),
    }
}

/// Read `(idVendor, idProduct)` for the USB device backing a netdev.
///
/// `/sys/class/net/<if>/device` is a symlink to the USB *interface* node
/// (e.g. `…/1-1:1.0`), which carries `bInterfaceClass` but NOT `idVendor` /
/// `idProduct` — those live on the parent USB *device* node (`…/1-1`). The
/// old read of `device/idVendor` therefore always missed on a USB adapter and
/// returned `None`, so the VID:PID table never disambiguated the (0BDA:A81A)
/// silicon and the driver-name fallback carried the whole classification.
///
/// Resolve the symlink to a real path, then walk UP at most a few parent dirs
/// until one holds both id files, and read them there. Bounded so a malformed
/// sysfs (or a non-USB iface) can never loop; `None` when not found.
#[cfg(target_os = "linux")]
pub(super) async fn usb_vid_pid(iface: &str) -> Option<(u16, u16)> {
    // Resolve the `device` symlink to the USB interface node's real path, then
    // walk up to the parent USB device node holding the id files.
    let link = format!("/sys/class/net/{}/device", iface);
    let start = tokio::fs::canonicalize(&link).await.ok()?;
    vid_pid_from_device_dir(&start)
}

/// Read the enumerated USB link speed (Mbps) for the USB device backing a
/// netdev. The `speed` file lives on the same USB *device* node as `idVendor`
/// (e.g. `…/1-1/speed` → "480"), one or more parents above the interface node
/// the `device` symlink points at — so this mirrors [`usb_vid_pid`]'s
/// parent-walk. `None` when the iface is not USB-backed or the file is
/// unreadable. A value of 12 (full-speed) on an RTL8812EU is the degraded path.
#[cfg(target_os = "linux")]
pub(super) async fn usb_speed_mbps(iface: &str) -> Option<u32> {
    let link = format!("/sys/class/net/{}/device", iface);
    let start = tokio::fs::canonicalize(&link).await.ok()?;
    speed_from_device_dir(&start)
}

/// Walk UP from a resolved USB interface node to the parent USB *device* node
/// carrying `speed`, and parse it as Mbps. Bounded to a few hops like
/// [`vid_pid_from_device_dir`]; `None` when no ancestor within the bound holds
/// the file. Pure so a fixture sysfs tree exercises it off a real SBC.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn speed_from_device_dir(start: &std::path::Path) -> Option<u32> {
    const MAX_PARENT_HOPS: usize = 4;
    let mut dir = start.to_path_buf();
    for _ in 0..=MAX_PARENT_HOPS {
        if let Ok(raw) = std::fs::read_to_string(dir.join("speed")) {
            if let Ok(mbps) = raw.trim().parse::<u32>() {
                return Some(mbps);
            }
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => break,
        }
    }
    None
}

/// Walk UP from a resolved USB interface node to the parent USB *device* node
/// that carries `idVendor` + `idProduct`, and read them there. The netdev's
/// `device` symlink points at the interface node (e.g. `…:1.0`), which has no
/// id files; the ids live one (sometimes more) levels up. Bounded to a few
/// hops so a malformed tree (or a non-USB iface whose `device` resolves
/// elsewhere) can never loop or climb out to the controller root. `None` when
/// no ancestor within the bound holds both files. Pure (sync fs reads on a real
/// path) so a fixture sysfs tree exercises the parent-walk off a real SBC.
#[cfg(any(target_os = "linux", test))]
fn vid_pid_from_device_dir(start: &std::path::Path) -> Option<(u16, u16)> {
    // 4 hops covers interface → device (typically 1 hop, extra slack for hubs)
    // without reaching the controller root.
    const MAX_PARENT_HOPS: usize = 4;
    let mut dir = start.to_path_buf();
    for _ in 0..=MAX_PARENT_HOPS {
        if let (Ok(vid_raw), Ok(pid_raw)) = (
            std::fs::read_to_string(dir.join("idVendor")),
            std::fs::read_to_string(dir.join("idProduct")),
        ) {
            let vid = u16::from_str_radix(vid_raw.trim(), 16).ok()?;
            let pid = u16::from_str_radix(pid_raw.trim(), 16).ok()?;
            return Some((vid, pid));
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => break,
        }
    }
    None
}

/// Read an interface's MAC address from `/sys/class/net/<if>/address`,
/// lower-cased, or `None` when unreadable or empty.
#[cfg(target_os = "linux")]
pub(super) async fn mac_address(iface: &str) -> Option<String> {
    let path = format!("/sys/class/net/{}/address", iface);
    tokio::fs::read_to_string(&path)
        .await
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

/// The USB device path (e.g. `1-1.2`) backing a netdev: the name of the USB
/// device node the `device` symlink's parent-walk lands on. Stable across
/// reboots for a given port, unlike the interface name. `None` when the iface
/// is not USB-backed.
#[cfg(target_os = "linux")]
pub(super) async fn usb_path(iface: &str) -> Option<String> {
    let link = format!("/sys/class/net/{}/device", iface);
    let start = tokio::fs::canonicalize(&link).await.ok()?;
    usb_path_from_device_dir(&start)
}

/// Walk UP from a resolved USB interface node to the USB *device* node that
/// carries `idVendor`, and return that node's directory name (the bus-port
/// path, e.g. `1-1.2`). Bounded like [`vid_pid_from_device_dir`]; `None` when
/// no ancestor within the bound is a USB device node.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn usb_path_from_device_dir(start: &std::path::Path) -> Option<String> {
    const MAX_PARENT_HOPS: usize = 4;
    let mut dir = start.to_path_buf();
    for _ in 0..=MAX_PARENT_HOPS {
        if dir.join("idVendor").is_file() {
            return dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty());
        }
        match dir.parent() {
            Some(parent) => dir = parent.to_path_buf(),
            None => break,
        }
    }
    None
}

/// Parse the `Supported interface modes:` block out of `iw phy <phy> info`.
/// Each mode sits on its own `* <mode>` line under the header; the block ends at
/// the next non-`*` line. Returns the mode names (e.g. `managed`, `monitor`) in
/// listed order. Pure helper, unit-tested independently of `iw`.
#[cfg(any(target_os = "linux", test))]
fn parse_supported_modes(info: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in info.lines() {
        let stripped = line.trim();
        if stripped.contains("Supported interface modes:") {
            in_section = true;
            continue;
        }
        if in_section {
            if let Some(rest) = stripped.strip_prefix("* ") {
                let mode = rest.trim();
                if !mode.is_empty() {
                    out.push(mode.to_string());
                }
            } else if !stripped.is_empty() && !stripped.starts_with('*') {
                // A non-bullet, non-blank line closes the modes section.
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn vid_pid_parent_walk_finds_ids_on_parent_device() {
        // Model the sysfs shape: the resolved `device` node is the USB
        // *interface* (`…:1.0`), which has bInterfaceClass but no id files; the
        // ids live on its parent USB *device* node. The walk must climb to it.
        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("1-1");
        let interface = device.join("1-1:1.0");
        std::fs::create_dir_all(&interface).unwrap();
        // Interface node: a class file but NO ids (the trap that returned None).
        std::fs::write(interface.join("bInterfaceClass"), "ff\n").unwrap();
        // Parent device node: the real ids.
        std::fs::write(device.join("idVendor"), "0bda\n").unwrap();
        std::fs::write(device.join("idProduct"), "a81a\n").unwrap();

        assert_eq!(vid_pid_from_device_dir(&interface), Some((0x0BDA, 0xA81A)));
    }

    #[cfg(unix)]
    #[test]
    fn usb_path_walk_names_the_usb_device_node() {
        // The interface node (`1-1.2:1.0`) has no ids; its parent device node
        // (`1-1.2`) does, and its directory name is the stable port path.
        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("1-1.2");
        let interface = device.join("1-1.2:1.0");
        std::fs::create_dir_all(&interface).unwrap();
        std::fs::write(device.join("idVendor"), "0bda\n").unwrap();
        assert_eq!(
            usb_path_from_device_dir(&interface).as_deref(),
            Some("1-1.2")
        );
        let bare = dir.path().join("x").join("y");
        std::fs::create_dir_all(&bare).unwrap();
        assert_eq!(usb_path_from_device_dir(&bare), None);
    }

    #[test]
    fn vid_pid_walk_returns_none_when_no_ancestor_has_ids() {
        // A tree with no id files anywhere within the bound yields None rather
        // than climbing out to the filesystem root.
        let dir = tempfile::tempdir().unwrap();
        let leaf = dir.path().join("a").join("b").join("c");
        std::fs::create_dir_all(&leaf).unwrap();
        assert_eq!(vid_pid_from_device_dir(&leaf), None);
    }

    #[cfg(unix)]
    #[test]
    fn speed_parent_walk_reads_speed_off_the_device_node() {
        // `speed` lives on the USB device node (same as the ids), one level up
        // from the interface node the `device` symlink resolves to.
        let dir = tempfile::tempdir().unwrap();
        let device = dir.path().join("1-1");
        let interface = device.join("1-1:1.0");
        std::fs::create_dir_all(&interface).unwrap();
        std::fs::write(device.join("speed"), "480\n").unwrap();
        assert_eq!(speed_from_device_dir(&interface), Some(480));

        // A full-speed enumeration (the degraded RTL path) reads back as 12.
        let dir2 = tempfile::tempdir().unwrap();
        let dev2 = dir2.path().join("8-1");
        std::fs::create_dir_all(&dev2).unwrap();
        std::fs::write(dev2.join("speed"), "12\n").unwrap();
        assert_eq!(speed_from_device_dir(&dev2), Some(12));
    }

    #[test]
    fn parse_supported_modes_extracts_bulleted_modes() {
        let info = "\
Wiphy phy0
	Supported interface modes:
		 * IBSS
		 * managed
		 * monitor
	Band 1:
		Frequencies:
";
        let modes = parse_supported_modes(info);
        assert_eq!(modes, vec!["IBSS", "managed", "monitor"]);
    }

    #[test]
    fn parse_supported_modes_absent_is_empty() {
        assert!(parse_supported_modes("Wiphy phy0\n\tBand 1:\n").is_empty());
        assert!(parse_supported_modes("").is_empty());
    }
}
