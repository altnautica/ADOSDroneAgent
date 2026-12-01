//! Camera discovery: CSI sensors through `rpicam-hello --list-cameras` and
//! V4L2 capture nodes through `v4l2-ctl`.
//!
//! Every command runs through the process-group [`crate::runner`] with its own
//! budget, so a wedged tool or node cannot stall the caller. Discovery is
//! best-effort: a missing tool, a timeout or unreadable output yields no
//! cameras from that source, never an error.
//!
//! V4L2 nodes are walked per `v4l2-ctl --list-devices` block. Only the first
//! usable node of a block becomes a camera (a UVC camera also exposes a
//! metadata node). A node's type comes from its kernel driver where sysfs names
//! one (`uvcvideo` is USB, `sunxi-vin` the Allwinner CSI capture, listed only
//! when it offers a format); without a known driver, SoC codec, ISP, decoder
//! and Pi `unicam` blocks are skipped by name. A node that is listed but no
//! longer opens (a just-unplugged camera) is skipped without consuming its
//! block, so a sibling node can still be tried.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::runner::{run_probe_output, ProbeOutput};

pub mod formats;

pub use formats::{best_mode, capabilities, parse_list_formats_ext, CameraFormat};

/// Budget for each listing command (`rpicam-hello`, `v4l2-ctl --list-devices`).
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// Budget for one node's format enumeration.
const FORMATS_TIMEOUT: Duration = Duration::from_secs(3);

/// The `hardware_role` of a real camera.
pub const ROLE_CAMERA: &str = "camera";

/// One discovered camera. This is the `cameras-discovered` sidecar's camera
/// entry and the video service's discovery input.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredCamera {
    pub name: String,
    /// `csi`, `usb`, `ip` or `framebus`.
    #[serde(rename = "type")]
    pub camera_type: String,
    pub device_path: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// Highest frame rate offered at `width` x `height`; 0 when unknown.
    #[serde(default)]
    pub fps: f64,
    /// The lowercase pixel formats the device offers, in device order.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// What the device offers per format and size.
    #[serde(default)]
    pub formats: Vec<CameraFormat>,
    #[serde(default)]
    pub hardware_role: String,
    /// Physical fingerprint the camera roster matches a declared leg against
    /// when the node was renamed: `{"usb": "vid:pid[:serial]"}` or
    /// `{"csi_sensor": <name>, "csi_port": <index>}`; empty when unreadable.
    #[serde(default, rename = "match")]
    pub camera_match: Map<String, Value>,
}

/// What discovery reads from the host. [`SystemHost`] is the real one.
pub trait CameraHost {
    /// Run `argv` within `timeout`; `None` when it could not start or overran.
    fn run(&self, argv: &[&str], timeout: Duration) -> Option<ProbeOutput>;
    /// The sysfs mount (`/sys`).
    fn sys_root(&self) -> &Path;
    /// Whether `node` still backs a live device.
    fn openable(&self, node: &str) -> bool;
}

/// The running host.
pub struct SystemHost;

impl CameraHost for SystemHost {
    fn run(&self, argv: &[&str], timeout: Duration) -> Option<ProbeOutput> {
        run_probe_output(argv, timeout)
    }

    fn sys_root(&self) -> &Path {
        Path::new("/sys")
    }

    /// Open the node read-write, non-blocking, and close it at once: the
    /// cheapest liveness check, with no streaming side effects. `EBUSY` is a
    /// real device another process (the running encoder) holds.
    fn openable(&self, node: &str) -> bool {
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(nix::fcntl::OFlag::O_NONBLOCK.bits())
                .open(node)
            {
                Ok(_) => true,
                Err(e) => e.raw_os_error() == Some(nix::errno::Errno::EBUSY as i32),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = node;
            false
        }
    }
}

/// Discover the cameras on this host: CSI sensors, then V4L2 nodes. Empty off
/// Linux.
pub fn discover_cameras() -> Vec<DiscoveredCamera> {
    if !cfg!(target_os = "linux") {
        tracing::debug!("camera_discovery_skip: CSI/USB discovery requires Linux");
        return Vec::new();
    }
    discover_with(&SystemHost)
}

/// [`discover_cameras`] over an injected host.
pub fn discover_with(host: &dyn CameraHost) -> Vec<DiscoveredCamera> {
    let mut cameras = discover_csi(host);
    cameras.extend(discover_v4l2(host));
    tracing::info!(total = cameras.len(), "camera_discovery_complete");
    cameras
}

/// CSI sensors from `rpicam-hello --list-cameras` (lines such as
/// `0 : imx219 [3280x2464 10-bit RGGB] ...`).
pub fn discover_csi(host: &dyn CameraHost) -> Vec<DiscoveredCamera> {
    let Some(out) = host.run(&["rpicam-hello", "--list-cameras"], LIST_TIMEOUT) else {
        return Vec::new();
    };
    if !out.success {
        return Vec::new();
    }
    let cameras = parse_rpicam_list(&format!("{}{}", out.stderr, out.stdout));
    if !cameras.is_empty() {
        tracing::info!(count = cameras.len(), "csi_cameras_found");
    }
    cameras
}

/// One `<index> : <sensor> [<W>x<H>` match in `line`.
fn rpicam_line(line: &str) -> Option<(u32, &str, u32, u32)> {
    let (left, right) = line.split_once(':')?;
    let left = left.trim_end();
    let digits = left.bytes().rev().take_while(u8::is_ascii_digit).count();
    let idx = left[left.len() - digits..].parse().ok()?;
    let right = right.trim_start();
    let bracket = right.find('[')?;
    let sensor = right[..bracket].trim_end();
    if sensor.is_empty() || sensor.contains(char::is_whitespace) {
        return None;
    }
    let dims = &right[bracket + 1..];
    let w_len = dims.bytes().take_while(u8::is_ascii_digit).count();
    let rest = dims[w_len..].strip_prefix('x')?;
    let h_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    let width = dims[..w_len].parse().ok()?;
    let height = rest[..h_len].parse().ok()?;
    Some((idx, sensor, width, height))
}

/// Parse `rpicam-hello --list-cameras` output.
pub fn parse_rpicam_list(text: &str) -> Vec<DiscoveredCamera> {
    text.lines()
        .filter_map(rpicam_line)
        .map(|(idx, sensor, width, height)| {
            let mut camera_match = Map::new();
            camera_match.insert("csi_sensor".into(), sensor.into());
            camera_match.insert("csi_port".into(), idx.into());
            DiscoveredCamera {
                name: format!("CSI-{idx} ({sensor})"),
                camera_type: "csi".into(),
                device_path: format!("/dev/video{idx}"),
                width,
                height,
                fps: 0.0,
                capabilities: vec!["h264".into(), "mjpeg".into()],
                formats: Vec::new(),
                hardware_role: ROLE_CAMERA.into(),
                camera_match,
            }
        })
        .collect()
}

/// One `v4l2-ctl --list-devices` block: the device name and its nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceBlock {
    pub name: String,
    pub nodes: Vec<String>,
}

/// Parse `v4l2-ctl --list-devices` output into device blocks. The name drops
/// trailing colons and the parenthesised bus info.
pub fn parse_list_devices(text: &str) -> Vec<DeviceBlock> {
    let mut blocks: Vec<DeviceBlock> = Vec::new();
    let mut open = false;
    for line in text.lines() {
        let stripped = line.trim();
        if stripped.is_empty() {
            open = false;
            continue;
        }
        if !line.starts_with('\t') && !line.starts_with("    ") {
            let name = stripped.trim_end_matches(':');
            let name = name.split('(').next().unwrap_or_default().trim();
            blocks.push(DeviceBlock {
                name: name.to_string(),
                nodes: Vec::new(),
            });
            open = true;
        } else if stripped.starts_with("/dev/video") {
            if !open {
                blocks.push(DeviceBlock {
                    name: String::new(),
                    nodes: Vec::new(),
                });
                open = true;
            }
            if let Some(b) = blocks.last_mut() {
                b.nodes.push(stripped.to_string());
            }
        }
    }
    blocks
}

/// A block an SoC codec, ISP, decoder or Pi unicam owns, judged by name (the
/// fallback when its driver is not a known camera driver).
pub fn is_internal_device(block_name: &str) -> bool {
    let name = block_name.to_lowercase();
    ["codec", "isp", "hevc", "rpivid", "unicam"]
        .iter()
        .any(|w| name.contains(w))
}

/// The `/sys/class/video4linux/<node>` directory of a device node.
fn class_dir(sys_root: &Path, node: &str) -> PathBuf {
    let base = Path::new(node.trim_end_matches('/'))
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    sys_root.join("class").join("video4linux").join(base)
}

/// The kernel driver bound behind a `/dev/videoN` node (`uvcvideo`,
/// `sunxi-vin`), or `None` when sysfs does not say.
pub fn v4l2_driver(node: &str, sys_root: &Path) -> Option<String> {
    let target =
        std::fs::read_link(class_dir(sys_root, node).join("device").join("driver")).ok()?;
    let name = target.file_name()?.to_string_lossy().into_owned();
    (!name.is_empty()).then_some(name)
}

/// The camera type a known driver settles.
fn driver_type(driver: Option<&str>) -> Option<&'static str> {
    match driver? {
        "uvcvideo" => Some("usb"),
        "sunxi-vin" => Some("csi"),
        _ => None,
    }
}

fn read_sysfs(path: &Path) -> Option<String> {
    let v = std::fs::read_to_string(path).ok()?;
    let v = v.trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// The USB fingerprint of a node: walk up from its sysfs device to the USB
/// device carrying `idVendor`/`idProduct` (and an optional `serial`). Empty
/// when sysfs has none (a non-USB node, a permission failure).
pub fn usb_match(node: &str, sys_root: &Path) -> Map<String, Value> {
    let mut out = Map::new();
    let Ok(mut dev) = std::fs::canonicalize(class_dir(sys_root, node).join("device")) else {
        return out;
    };
    if !dev.is_dir() {
        return out;
    }
    for _ in 0..8 {
        if let (Some(vid), Some(pid)) = (
            read_sysfs(&dev.join("idVendor")),
            read_sysfs(&dev.join("idProduct")),
        ) {
            let mut fp = format!("{}:{}", vid.to_lowercase(), pid.to_lowercase());
            if let Some(serial) = read_sysfs(&dev.join("serial")) {
                fp = format!("{fp}:{serial}");
            }
            out.insert("usb".into(), fp.into());
            return out;
        }
        if !dev.pop() {
            break;
        }
    }
    out
}

/// V4L2 cameras from `v4l2-ctl --list-devices`. Its stdout is parsed whatever
/// the exit status: it exits non-zero when any node fails to open but still
/// lists the good ones.
pub fn discover_v4l2(host: &dyn CameraHost) -> Vec<DiscoveredCamera> {
    let Some(out) = host.run(&["v4l2-ctl", "--list-devices"], LIST_TIMEOUT) else {
        return Vec::new();
    };
    let mut cameras = Vec::new();
    for block in parse_list_devices(&out.stdout) {
        for node in &block.nodes {
            let driver = v4l2_driver(node, host.sys_root());
            let kind = driver_type(driver.as_deref());
            if kind.is_none() && is_internal_device(&block.name) {
                break;
            }
            if !host.openable(node) {
                tracing::debug!(device = %node, name = %block.name, "usb_camera_node_unopenable");
                continue;
            }
            let formats = host
                .run(
                    &["v4l2-ctl", "--list-formats-ext", "-d", node],
                    FORMATS_TIMEOUT,
                )
                .map(|o| parse_list_formats_ext(&o.stdout))
                .unwrap_or_default();
            if kind == Some("csi") && formats.is_empty() {
                tracing::debug!(device = %node, ?driver, "csi_node_without_formats");
                continue;
            }
            let (width, height, fps) = best_mode(&formats);
            cameras.push(DiscoveredCamera {
                name: if block.name.is_empty() {
                    "USB Camera".into()
                } else {
                    block.name.clone()
                },
                camera_type: kind.unwrap_or("usb").into(),
                device_path: node.clone(),
                width,
                height,
                fps,
                capabilities: capabilities(&formats),
                formats,
                hardware_role: ROLE_CAMERA.into(),
                camera_match: usb_match(node, host.sys_root()),
            });
            break;
        }
    }
    if !cameras.is_empty() {
        tracing::info!(count = cameras.len(), "usb_cameras_found");
    }
    cameras
}

#[cfg(all(test, unix))]
#[path = "cameras_tests.rs"]
mod tests;
