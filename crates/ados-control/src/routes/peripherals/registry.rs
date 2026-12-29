//! Which registered peripherals are connected now.
//!
//! Best-effort: a `regex` match looks for a device path under `/dev`, narrowed
//! by sysfs attributes and, on an I2C bus, by a device answering at one of the
//! manifest's addresses; a `vid`/`pid` match walks the USB tree. Verdicts are
//! kept [`PROBE_TTL`], and the time a device was last seen outlives them, so a
//! dropped device still says when it was there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use ados_protocol::ws_ticket::now_unix;
use parking_lot::Mutex;
use regex::Regex;

use super::i2c;
use super::manifest::{self, PeripheralManifest};

const PROBE_TTL: Duration = Duration::from_secs(5);

/// The host trees the matches read.
#[derive(Debug, Clone)]
pub struct HostTree {
    pub dev: PathBuf,
    pub sys: PathBuf,
}

impl Default for HostTree {
    fn default() -> Self {
        Self {
            dev: PathBuf::from("/dev"),
            sys: PathBuf::from("/sys"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Verdict {
    connected: bool,
    at: Instant,
    last_seen: Option<f64>,
}

/// The manifests one node registered and what is known of their devices.
pub struct Registry {
    manifests: Vec<PeripheralManifest>,
    host: HostTree,
    verdicts: Mutex<HashMap<String, Verdict>>,
}

/// One registry per manifest directory, loaded on first use.
static REGISTRIES: LazyLock<Mutex<HashMap<PathBuf, Arc<Registry>>>> =
    LazyLock::new(Default::default);

/// The registry over `<etc_dir>/peripherals`.
pub fn for_etc_dir(etc_dir: &Path) -> Arc<Registry> {
    let dir = etc_dir.join("peripherals");
    let mut all = REGISTRIES.lock();
    Arc::clone(
        all.entry(dir.clone())
            .or_insert_with(|| Arc::new(Registry::new(manifest::load(&dir), HostTree::default()))),
    )
}

impl Registry {
    pub fn new(manifests: Vec<PeripheralManifest>, host: HostTree) -> Self {
        Self {
            manifests,
            host,
            verdicts: Mutex::default(),
        }
    }

    pub fn manifests(&self) -> &[PeripheralManifest] {
        &self.manifests
    }

    pub fn get(&self, id: &str) -> Option<&PeripheralManifest> {
        self.manifests.iter().find(|m| m.id == id)
    }

    /// Whether the device is connected, and when it was last seen (unix
    /// seconds). Blocking.
    pub fn state(&self, manifest: &PeripheralManifest) -> (bool, Option<f64>) {
        let known = self.verdicts.lock().get(&manifest.id).copied();
        if let Some(v) = known.filter(|v| v.at.elapsed() < PROBE_TTL) {
            return (v.connected, v.last_seen);
        }
        let at = Instant::now();
        let connected = self.host.connected(manifest);
        let last_seen = if connected {
            Some(now_unix() as f64)
        } else {
            known.and_then(|v| v.last_seen)
        };
        let verdict = Verdict {
            connected,
            at,
            last_seen,
        };
        self.verdicts.lock().insert(manifest.id.clone(), verdict);
        (connected, last_seen)
    }
}

/// `pattern` anchored at both ends, so it matches a whole value.
fn whole(pattern: &str) -> Option<Regex> {
    Regex::new(&format!("^(?:{pattern})$")).ok()
}

impl HostTree {
    fn connected(&self, manifest: &PeripheralManifest) -> bool {
        let m = &manifest.matches;
        if let Some(pattern) = m.regex.as_deref().filter(|p| !p.is_empty()) {
            let attrs: Option<Vec<(&str, Regex)>> = m
                .sysfs
                .iter()
                .map(|(attr, want)| Some((attr.as_str(), whole(want)?)))
                .collect();
            let (Some(path), Some(attrs)) = (whole(pattern), attrs) else {
                tracing::warn!(id = %manifest.id, pattern, "peripheral pattern invalid");
                return false;
            };
            let addresses = manifest.i2c_addresses();
            return self.nodes().iter().any(|(node, name)| {
                path.is_match(name)
                    && attrs
                        .iter()
                        .all(|(attr, want)| self.values(node, attr).iter().any(|v| want.is_match(v)))
                    // The bus node alone is not a device on it.
                    && (addresses.is_empty()
                        || !name.starts_with("/dev/i2c-")
                        || i2c::answers(node, &addresses))
            });
        }
        let hex = |id: &Option<String>| {
            let id = id.as_deref().unwrap_or("").to_lowercase();
            id.strip_prefix("0x").unwrap_or(&id).to_string()
        };
        let (vid, pid) = (hex(&m.vid), hex(&m.pid));
        (!vid.is_empty() || !pid.is_empty()) && self.usb_id_present(&vid, &pid)
    }

    /// Every candidate node: its real path, and the `/dev/...` name a pattern
    /// is tried on. `/dev` itself and the serial by-id links only, so a link
    /// loop further down cannot trap the walk.
    fn nodes(&self) -> Vec<(PathBuf, String)> {
        ["", "serial/by-id"]
            .iter()
            .flat_map(|sub| {
                let entries = std::fs::read_dir(self.dev.join(sub)).ok();
                let entries = entries.into_iter().flatten().flatten();
                entries.map(move |e| {
                    let name = Path::new("/dev").join(sub).join(e.file_name());
                    (e.path(), name.to_string_lossy().into_owned())
                })
            })
            .collect()
    }

    /// `attr` of `node` under every device class that has the node.
    fn values(&self, node: &Path, attr: &str) -> Vec<String> {
        let Some(name) = node.file_name() else {
            return Vec::new();
        };
        let classes = std::fs::read_dir(self.sys.join("class")).ok();
        classes
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|class| {
                let target = class.path().join(name).join(attr);
                match std::fs::read_link(&target) {
                    Ok(link) => Some(link.file_name()?.to_string_lossy().into_owned()),
                    Err(_) => Some(std::fs::read_to_string(target).ok()?.trim().to_string()),
                }
            })
            .collect()
    }

    fn usb_id_present(&self, vid: &str, pid: &str) -> bool {
        let devices = std::fs::read_dir(self.sys.join("bus/usb/devices")).ok();
        devices.into_iter().flatten().flatten().any(|device| {
            let is = |file: &str, want: &str| {
                want.is_empty()
                    || std::fs::read_to_string(device.path().join(file))
                        .is_ok_and(|v| v.trim().eq_ignore_ascii_case(want))
            };
            is("idVendor", vid) && is("idProduct", pid)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> (tempfile::TempDir, HostTree) {
        let dir = tempfile::tempdir().unwrap();
        let host = HostTree {
            dev: dir.path().join("dev"),
            sys: dir.path().join("sys"),
        };
        std::fs::create_dir_all(host.dev.join("serial/by-id")).unwrap();
        std::fs::create_dir_all(host.sys.join("class")).unwrap();
        (dir, host)
    }

    fn manifest(matches: &str) -> PeripheralManifest {
        serde_norway::from_str(&format!(
            "id: oem.x\ndisplay_name: X\ntransport: usb\nmatch: {matches}\n"
        ))
        .unwrap()
    }

    fn put(path: PathBuf, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_path_pattern_matches_whole_names_only() {
        let (_dir, host) = host();
        put(host.dev.join("video10"), "");
        put(host.dev.join("serial/by-id/usb-Oem_Pad-if00"), "");
        assert!(host.connected(&manifest(r"{regex: '/dev/video\d+'}")));
        assert!(!host.connected(&manifest("{regex: '/dev/video1'}")));
        assert!(host.connected(&manifest("{regex: '/dev/serial/by-id/usb-Oem_.*'}")));
        assert!(!host.connected(&manifest("{regex: '/dev/video('}")));
        assert!(!host.connected(&manifest("{}")));
    }

    #[cfg(unix)]
    #[test]
    fn a_sysfs_attribute_narrows_a_path_match() {
        let (_dir, host) = host();
        put(host.dev.join("video0"), "");
        let node = host.sys.join("class/video4linux/video0");
        put(node.join("name"), "Oem Cam\n");
        std::fs::create_dir_all(node.join("device")).unwrap();
        std::os::unix::fs::symlink("../../drivers/uvcvideo", node.join("device/driver")).unwrap();
        let with = |attr: &str, want: &str| {
            host.connected(&manifest(&format!(
                r"{{regex: '/dev/video\d+', sysfs: {{'{attr}': '{want}'}}}}"
            )))
        };
        assert!(with("device/driver", "uvcvideo"));
        assert!(!with("device/driver", "uvc"));
        assert!(with("name", "Oem .*"));
        assert!(!with("absent", ".*"));
    }

    #[test]
    fn usb_ids_match_together_on_one_device() {
        let (_dir, host) = host();
        let usb = host.sys.join("bus/usb/devices");
        put(usb.join("1-1/idVendor"), "1a2b\n");
        put(usb.join("1-1/idProduct"), "0001\n");
        put(usb.join("1-2/idVendor"), "ffff\n");
        put(usb.join("1-2/idProduct"), "0002\n");
        assert!(host.connected(&manifest("{vid: '0x1A2B', pid: '0x0001'}")));
        assert!(host.connected(&manifest("{vid: '1a2b'}")));
        assert!(!host.connected(&manifest("{vid: '0x1a2b', pid: '0x0002'}")));
    }

    #[cfg(unix)]
    #[test]
    fn last_seen_survives_the_device_going_away() {
        let (_dir, host) = host();
        put(host.dev.join("fb1"), "");
        let registry = Registry::new(vec![manifest("{regex: '/dev/fb1'}")], host.clone());
        let entry = &registry.manifests()[0];
        let (connected, seen) = registry.state(entry);
        assert!(connected && seen.is_some());
        std::fs::remove_file(host.dev.join("fb1")).unwrap();
        // Still inside the reuse window.
        assert!(registry.state(entry).0);
        let mut verdicts = registry.verdicts.lock();
        let verdict = verdicts.get_mut("oem.x").unwrap();
        verdict.at = Instant::now().checked_sub(PROBE_TTL).unwrap();
        drop(verdicts);
        assert_eq!(registry.state(entry), (false, seen));
    }
}
