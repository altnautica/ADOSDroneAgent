//! Camera discovery for the orchestrator.
//!
//! The probe itself is [`ados_hal_probe::probe::cameras`] (rpicam + v4l2, with
//! the `O_RDWR | O_NONBLOCK` ghost-node filter that drops a just-unplugged USB
//! node). It runs once per stream (re)start on a blocking worker under
//! [`DISCOVERY_TIMEOUT`]; every camera it finds is recorded in the
//! `cameras-discovered` sidecar the camera-roster route reads, and the primary
//! is the first real camera in type order (CSI, then USB, then IP), settled
//! against the roster by [`DiscoveryResult::assign_primary`]. A probe that
//! overruns or fails is treated as no camera, never an error: the
//! orchestrator's no-primary retry path then takes over.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ados_config::camera_source::redact_userinfo;
use serde::{Deserialize, Serialize};

pub use ados_hal_probe::probe::cameras::{CameraFormat, DiscoveredCamera, ROLE_CAMERA};

use crate::camera_state::CameraStateSnapshot;
use crate::encoder::{CameraInfo, CameraType};

mod assign;
pub(crate) use assign::names_device;
#[cfg(test)]
mod formats_tests;

/// Wall-clock budget for one discovery. The listing tools each carry a 10 s
/// budget of their own; 12 s still bounds the orchestrator's start path.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(12);

/// Version of the `cameras-discovered` sidecar.
const CAMERAS_DISCOVERED_VERSION: u32 = 1;

/// The probe a discovery runs: [`probe_host`] in service, a stand-in in tests.
pub type CameraProbe = fn() -> Vec<DiscoveredCamera>;

/// The primary-camera block (`null` when no camera won the assignment).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Primary {
    pub device_path: String,
    pub name: String,
}

/// A discovery: every camera found and the chosen primary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiscoveryResult {
    #[serde(default)]
    pub cameras: Vec<DiscoveredCamera>,
    #[serde(default)]
    pub primary: Option<Primary>,
    /// Real cameras only (codecs and ISPs never count).
    #[serde(default)]
    pub total_cameras: u32,
}

impl DiscoveryResult {
    /// An empty result (no cameras, no primary) — what a failed / timed-out
    /// discovery collapses to.
    pub fn empty() -> Self {
        Self {
            cameras: Vec::new(),
            primary: None,
            total_cameras: 0,
        }
    }

    /// The result for the cameras a probe found: the first real camera in type
    /// order (CSI, USB, IP) is the primary.
    pub fn from_cameras(cameras: Vec<DiscoveredCamera>) -> Self {
        let total = cameras
            .iter()
            .filter(|c| c.hardware_role == ROLE_CAMERA)
            .count();
        let mut result = Self {
            cameras,
            primary: None,
            total_cameras: u32::try_from(total).unwrap_or(u32::MAX),
        };
        result.assign_primary("", &[], false);
        result
    }

    /// A single-camera result standing in for an explicit network capture
    /// source (`rtsp://…` / `http://…`), so the network path reuses the whole
    /// discovery-driven start sequence unchanged: `primary_camera_info()` yields
    /// an [`CameraType::Ip`] camera, the encoder detector picks the ffmpeg
    /// network-input backend, and the camera-state sidecar reports the source as
    /// the ready primary. No local V4L2/CSI probe runs.
    pub fn for_network_source(url: &str) -> Self {
        Self {
            cameras: vec![DiscoveredCamera {
                name: url.to_string(),
                camera_type: "ip".to_string(),
                device_path: url.to_string(),
                capabilities: vec!["rtsp".to_string()],
                hardware_role: "primary".to_string(),
                ..Default::default()
            }],
            primary: Some(Primary {
                device_path: url.to_string(),
                name: url.to_string(),
            }),
            total_cameras: 1,
        }
    }

    /// A single-camera result standing in for a camera the vision engine
    /// captures (`framebus://<camera_id>`): a [`CameraType::Framebus`] primary
    /// whose encoder reads the frame bus, with no local probe.
    pub fn for_framebus_source(camera_id: &str) -> Self {
        let source = ados_config::cameras::framebus_source(camera_id);
        Self {
            cameras: vec![DiscoveredCamera {
                name: camera_id.to_string(),
                camera_type: "framebus".to_string(),
                device_path: source.clone(),
                capabilities: vec!["framebus".to_string()],
                hardware_role: "primary".to_string(),
                ..Default::default()
            }],
            primary: Some(Primary {
                device_path: source,
                name: camera_id.to_string(),
            }),
            total_cameras: 1,
        }
    }

    /// The `CameraInfo` the encoder builder reads for the primary, if any.
    /// Resolves the primary's `device_path` against the full camera list so
    /// the encoder gets the capability list (which the `primary` block does
    /// not carry). Falls back to a minimal `CameraInfo` when the primary path
    /// is not in the list (shouldn't happen, but never panic).
    pub fn primary_camera_info(&self) -> Option<CameraInfo> {
        let primary = self.primary.as_ref()?;
        if let Some(found) = self
            .cameras
            .iter()
            .find(|c| c.device_path == primary.device_path)
        {
            Some(camera_info(found))
        } else {
            Some(CameraInfo {
                camera_type: CameraType::Usb,
                device_path: primary.device_path.clone(),
                capabilities: Vec::new(),
            })
        }
    }

    /// The `CameraInfo` of the discovered camera at `source` (a device path,
    /// matched as given or through its resolved node, so a `/dev/v4l/by-id/…`
    /// link finds its `/dev/videoN`), or `None` when discovery did not list it.
    /// A secondary leg reads its capability list from here.
    pub fn camera_info_for(&self, source: &str) -> Option<CameraInfo> {
        let resolved = std::fs::canonicalize(source).ok();
        self.cameras
            .iter()
            .find(|c| {
                c.device_path == source
                    || resolved.is_some() && std::fs::canonicalize(&c.device_path).ok() == resolved
            })
            .map(camera_info)
    }

    /// The camera-state sidecar snapshot for this result, applying the
    /// ready-gate (a primary plus at least one live camera → `ready`). A network
    /// camera is named without its login: every status surface reads this file.
    pub fn camera_state_snapshot(&self) -> CameraStateSnapshot {
        let shown = |s: &str| Some(redact_userinfo(s).into_owned());
        let primary = self
            .primary
            .as_ref()
            .map(|p| (shown(&p.device_path), shown(&p.name)));
        CameraStateSnapshot::from_discovery(primary, self.total_cameras)
    }
}

/// The encoder's [`CameraType`] for a discovered camera. Unknown / absent types
/// default to USB (the ffmpeg `libx264` path), the least specific backend.
pub fn camera_type(camera: &DiscoveredCamera) -> CameraType {
    match camera.camera_type.as_str() {
        "csi" => CameraType::Csi,
        "ip" => CameraType::Ip,
        "framebus" => CameraType::Framebus,
        _ => CameraType::Usb,
    }
}

/// The encoder's [`CameraInfo`] view (type + device path + caps). A camera
/// that lists `formats` but no `capabilities` still yields the formats it
/// offers, in device order.
pub fn camera_info(camera: &DiscoveredCamera) -> CameraInfo {
    let mut capabilities = camera.capabilities.clone();
    if capabilities.is_empty() {
        for f in &camera.formats {
            let fourcc = f.fourcc.to_lowercase();
            if !capabilities.contains(&fourcc) {
                capabilities.push(fourcc);
            }
        }
    }
    CameraInfo {
        camera_type: camera_type(camera),
        device_path: camera.device_path.clone(),
        capabilities,
    }
}

/// The `cameras-discovered` sidecar body.
#[derive(Serialize)]
struct DiscoveredSidecar<'a> {
    version: u32,
    updated_at_unix: f64,
    cameras: &'a [DiscoveredCamera],
}

/// Probe this host's cameras and record them in the `cameras-discovered`
/// sidecar. A write failure (a read-only run dir on a dev host) is logged and
/// never affects the result.
pub fn probe_host() -> Vec<DiscoveredCamera> {
    let cameras = ados_hal_probe::probe::cameras::discover_cameras();
    let path = ados_protocol::paths::cameras_discovered_json();
    let body = DiscoveredSidecar {
        version: CAMERAS_DISCOVERED_VERSION,
        updated_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0),
        cameras: &cameras,
    };
    if let Err(e) = ados_protocol::sidecar::write_json_atomic(&path, &body, 0o644) {
        tracing::debug!(path = %path.display(), error = %e, "camera_discovery_sidecar_write_failed");
    }
    cameras
}

/// Run `probe` on a blocking worker within `timeout`. An overrun or a
/// panicked probe collapses to [`DiscoveryResult::empty`] (logged), so the
/// orchestrator's no-primary path takes over.
pub async fn discover(probe: CameraProbe, timeout: Duration) -> DiscoveryResult {
    match tokio::time::timeout(timeout, tokio::task::spawn_blocking(probe)).await {
        Ok(Ok(cameras)) => DiscoveryResult::from_cameras(cameras),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "camera_discovery_failed; treating as no primary");
            DiscoveryResult::empty()
        }
        Err(_) => {
            tracing::warn!(
                timeout_s = timeout.as_secs(),
                "camera_discovery_timed_out; treating as no primary"
            );
            DiscoveryResult::empty()
        }
    }
}

// The camera-state sidecar is written in exactly one place — the
// orchestrator's `persist_pipeline_outcome` — because a writer that builds the
// snapshot from discovery alone resets `pipeline_state` to `unknown` and
// erases the outcome a live pipeline just stamped. `camera_state_snapshot()`
// above is the discovery half of that snapshot; it does not write.

/// A discovery result from its JSON form (test fixtures).
#[cfg(test)]
pub(crate) fn from_json(json: &str) -> Option<DiscoveryResult> {
    serde_json::from_str(json).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANNED: &str = r#"{"cameras":[{"name":"CSI-0 (imx219)","type":"csi","device_path":"/dev/video0","width":3280,"height":2464,"capabilities":["h264","mjpeg"],"hardware_role":"camera"},{"name":"HD USB Camera","type":"usb","device_path":"/dev/video1","width":0,"height":0,"capabilities":["mjpeg","yuyv"],"hardware_role":"camera"}],"primary":{"device_path":"/dev/video0","name":"CSI-0 (imx219)"},"total_cameras":2}"#;

    fn cam(kind: &str, path: &str, role: &str) -> DiscoveredCamera {
        DiscoveredCamera {
            name: format!("{kind} {path}"),
            camera_type: kind.into(),
            device_path: path.into(),
            hardware_role: role.into(),
            ..Default::default()
        }
    }

    #[test]
    fn parses_canned_discovery_json() {
        let r = from_json(CANNED).expect("parses");
        assert_eq!(r.cameras.len(), 2);
        assert_eq!(r.total_cameras, 2);
        let primary = r.primary.as_ref().unwrap();
        assert_eq!(primary.device_path, "/dev/video0");
        assert_eq!(primary.name, "CSI-0 (imx219)");
        assert_eq!(r.cameras[0].camera_type, "csi");
        assert_eq!(r.cameras[0].capabilities, vec!["h264", "mjpeg"]);
    }

    #[test]
    fn camera_type_mapping() {
        let of = |kind: &str| camera_type(&cam(kind, "/dev/video0", "camera"));
        assert_eq!(of("csi"), CameraType::Csi);
        assert_eq!(of("usb"), CameraType::Usb);
        assert_eq!(of("ip"), CameraType::Ip);
        // An unknown / empty type falls back to USB (ffmpeg path).
        assert_eq!(of("thunderbolt"), CameraType::Usb);
    }

    /// The probe's pick: real cameras only, CSI before USB before IP; the
    /// count leaves codecs out.
    #[test]
    fn the_first_real_camera_in_type_order_is_the_primary() {
        let r = DiscoveryResult::from_cameras(vec![
            cam("usb", "/dev/video11", "codec"),
            cam("ip", "rtsp://cam", "camera"),
            cam("usb", "/dev/video2", "camera"),
            cam("csi", "/dev/video0", "camera"),
        ]);
        assert_eq!(r.primary.unwrap().device_path, "/dev/video0");
        assert_eq!(r.total_cameras, 3);
        let usb = DiscoveryResult::from_cameras(vec![
            cam("usb", "/dev/video11", "codec"),
            cam("usb", "/dev/video2", "camera"),
        ]);
        assert_eq!(usb.primary.unwrap().device_path, "/dev/video2");
        let none = DiscoveryResult::from_cameras(vec![cam("usb", "/dev/video11", "codec")]);
        assert!(none.primary.is_none());
        assert_eq!(none.total_cameras, 0);
    }

    #[test]
    fn primary_camera_info_resolves_capabilities() {
        let r = from_json(CANNED).unwrap();
        let info = r.primary_camera_info().expect("primary present");
        assert_eq!(info.camera_type, CameraType::Csi);
        assert_eq!(info.device_path, "/dev/video0");
        // The capability list comes from the matched camera-list entry, not
        // the primary block (which carries none).
        assert_eq!(info.capabilities, vec!["h264", "mjpeg"]);
    }

    #[test]
    fn for_network_source_is_a_ready_ip_primary() {
        let url = "rtsp://10.0.0.9:554/live";
        let r = DiscoveryResult::for_network_source(url);
        assert_eq!(r.total_cameras, 1);
        let info = r.primary_camera_info().expect("primary present");
        assert_eq!(info.camera_type, CameraType::Ip);
        assert_eq!(info.device_path, url);
        let s = r.camera_state_snapshot();
        assert_eq!(s.state, ados_protocol::camera_state::CameraState::Ready);
        assert_eq!(s.primary_path.as_deref(), Some(url));
        assert_eq!(s.total_cameras, 1);
    }

    #[test]
    fn a_network_camera_is_published_without_its_login() {
        let url = "rtsp://user:secret@10.0.0.9:554/live?channel=1";
        let r = DiscoveryResult::for_network_source(url);
        // The encoder still opens the full URL.
        assert_eq!(r.primary_camera_info().unwrap().device_path, url);
        let s = r.camera_state_snapshot();
        let shown = "rtsp://***@10.0.0.9:554/live?channel=1";
        assert_eq!(s.primary_path.as_deref(), Some(shown));
        assert_eq!(s.primary_name.as_deref(), Some(shown));
    }

    #[test]
    fn camera_state_snapshot_ready_when_primary_present() {
        let r = from_json(CANNED).unwrap();
        let s = r.camera_state_snapshot();
        assert_eq!(s.state, ados_protocol::camera_state::CameraState::Ready);
        assert_eq!(s.primary_path.as_deref(), Some("/dev/video0"));
        assert_eq!(s.total_cameras, 2);
    }

    #[test]
    fn empty_and_no_primary() {
        let empty = DiscoveryResult::from_cameras(Vec::new());
        assert_eq!(empty, DiscoveryResult::empty());
        assert!(empty.primary_camera_info().is_none());
        assert_eq!(
            empty.camera_state_snapshot().state,
            ados_protocol::camera_state::CameraState::Missing
        );
    }

    #[tokio::test]
    async fn discover_runs_the_probe_and_picks_its_primary() {
        fn two() -> Vec<DiscoveredCamera> {
            vec![
                cam("usb", "/dev/video2", "camera"),
                cam("csi", "/dev/video0", "camera"),
            ]
        }
        let r = discover(two, Duration::from_secs(2)).await;
        assert_eq!(r.primary.unwrap().device_path, "/dev/video0");
        assert_eq!(r.total_cameras, 2);
    }

    #[tokio::test]
    async fn an_overrunning_or_panicking_probe_is_no_camera() {
        fn slow() -> Vec<DiscoveredCamera> {
            std::thread::sleep(Duration::from_millis(500));
            vec![cam("usb", "/dev/video2", "camera")]
        }
        fn broken() -> Vec<DiscoveredCamera> {
            panic!("probe failed")
        }
        let r = discover(slow, Duration::from_millis(20)).await;
        assert_eq!(r, DiscoveryResult::empty());
        assert_eq!(
            discover(broken, Duration::from_secs(2)).await,
            DiscoveryResult::empty()
        );
    }

    /// The sidecar the camera-roster route reads: every camera with every
    /// field, under the run dir.
    #[test]
    fn the_sidecar_body_carries_every_camera_field() {
        let cams = vec![cam("usb", "/dev/video2", "camera")];
        let body = serde_json::to_value(DiscoveredSidecar {
            version: CAMERAS_DISCOVERED_VERSION,
            updated_at_unix: 1.5,
            cameras: &cams,
        })
        .unwrap();
        assert_eq!(body["version"], 1);
        assert_eq!(body["updated_at_unix"], 1.5);
        let c = &body["cameras"][0];
        for key in [
            "name",
            "type",
            "device_path",
            "width",
            "height",
            "fps",
            "capabilities",
            "formats",
            "hardware_role",
            "match",
        ] {
            assert!(c.get(key).is_some(), "missing {key}");
        }
    }
}
