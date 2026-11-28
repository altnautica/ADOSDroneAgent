use std::collections::HashMap;
use std::path::PathBuf;

use super::*;

const UVC_MJPEG_YUYV: &str = "ioctl: VIDIOC_ENUM_FMT\n\tType: Video Capture\n\n\
\t[0]: 'MJPG' (Motion-JPEG, compressed)\n\
\t\tSize: Discrete 1920x1080\n\
\t\t\tInterval: Discrete 0.033s (30.000 fps)\n\
\t\t\tInterval: Discrete 0.040s (25.000 fps)\n\
\t\t\tInterval: Discrete 0.067s (15.000 fps)\n\
\t\tSize: Discrete 1280x720\n\
\t\t\tInterval: Discrete 0.017s (60.000 fps)\n\
\t\t\tInterval: Discrete 0.033s (30.000 fps)\n\
\t\tSize: Discrete 640x480\n\
\t\t\tInterval: Discrete 0.033s (30.000 fps)\n\
\t[1]: 'YUYV' (YUYV 4:2:2)\n\
\t\tSize: Discrete 640x480\n\
\t\t\tInterval: Discrete 0.033s (30.000 fps)\n\
\t\t\tInterval: Discrete 0.067s (15.000 fps)\n\
\t\tSize: Discrete 1280x720\n\
\t\t\tInterval: Discrete 0.100s (10.000 fps)\n\
\t\tSize: Discrete 1920x1080\n\
\t\t\tInterval: Discrete 0.200s (5.000 fps)\n";

const UVC_YUYV_ONLY: &str = "ioctl: VIDIOC_ENUM_FMT\n\tType: Video Capture\n\n\
\t[0]: 'YUYV' (YUYV 4:2:2)\n\
\t\tSize: Discrete 640x480\n\
\t\t\tInterval: Discrete 0.033s (30.000 fps)\n\
\t\tSize: Discrete 320x240\n\
\t\t\tInterval: Discrete 0.033s (30.000 fps)\n\
\t\t\tInterval: Discrete 0.050s (20.000 fps)\n";

const CSI_STEPWISE: &str = "ioctl: VIDIOC_ENUM_FMT\n\tType: Video Capture Multiplanar\n\n\
\t[0]: 'NV12' (Y/UV 4:2:0)\n\
\t\tSize: Stepwise 32x32 - 3840x2160 with step 2/2\n\
\t\t\tInterval: Stepwise 0.033s - 1.000s with step 0.000s (1.000-30.000 fps)\n\
\t[1]: 'NV21' (Y/VU 4:2:0)\n\
\t[2]: 'YU12' (Planar YUV 4:2:0)\n\
\t\tSize: Continuous 32x32 - 1920x1080\n\
\t\t\tInterval: Continuous 0.017s - 1.000s (1.000-60.000 fps)\n";

const CSI_NO_SENSOR: &str = "ioctl: VIDIOC_ENUM_FMT\n\tType: Video Capture Multiplanar\n\n";

const LIST_CSI_AND_UVC: &str = "sunxi-vin (platform:vin_video0):\n\t/dev/video0\n\t/dev/video1\n\n\
Generic UVC Camera: Generic UVC (usb-ehci-1.1):\n\t/dev/video2\n\t/dev/video3\n\n\
Second UVC Camera: Generic UVC (usb-ehci-1.2):\n\t/dev/video4\n\t/dev/video5\n\n";

fn fmt(fourcc: &str, width: u32, height: u32, fps: &[f64]) -> CameraFormat {
    CameraFormat {
        fourcc: fourcc.into(),
        width,
        height,
        fps: fps.to_vec(),
    }
}

#[test]
fn uvc_mjpeg_and_yuyv_formats() {
    let f = parse_list_formats_ext(UVC_MJPEG_YUYV);
    assert_eq!(capabilities(&f), ["mjpeg", "yuyv"]);
    assert_eq!(f[0], fmt("mjpeg", 1920, 1080, &[30.0, 25.0, 15.0]));
    assert_eq!(f[1].fps, [60.0, 30.0]);
    let tail: Vec<_> = f[3..]
        .iter()
        .map(|e| (e.fourcc.as_str(), e.width, e.height))
        .collect();
    assert_eq!(
        tail,
        [
            ("yuyv", 640, 480),
            ("yuyv", 1280, 720),
            ("yuyv", 1920, 1080)
        ]
    );
    // Largest size, then its fastest rate.
    assert_eq!(best_mode(&f), (1920, 1080, 30.0));
}

#[test]
fn yuyv_only_formats() {
    let f = parse_list_formats_ext(UVC_YUYV_ONLY);
    assert_eq!(capabilities(&f), ["yuyv"]);
    assert_eq!(f[1], fmt("yuyv", 320, 240, &[30.0, 20.0]));
    assert_eq!(best_mode(&f), (640, 480, 30.0));
}

#[test]
fn stepwise_continuous_and_sizeless_formats() {
    let f = parse_list_formats_ext(CSI_STEPWISE);
    assert_eq!(
        f,
        [
            fmt("nv12", 3840, 2160, &[30.0]),
            fmt("nv21", 0, 0, &[]),
            fmt("yu12", 1920, 1080, &[60.0]),
        ]
    );
    assert_eq!(best_mode(&f), (3840, 2160, 30.0));
}

#[test]
fn nothing_offered() {
    let f = parse_list_formats_ext(CSI_NO_SENSOR);
    assert!(f.is_empty());
    assert!(capabilities(&f).is_empty());
    assert_eq!(best_mode(&f), (0, 0, 0.0));
}

#[test]
fn rpicam_lines_become_csi_cameras_with_their_fingerprint() {
    let out = "Available cameras\n-----------------\n\
1 : imx219 [3280x2464 10-bit RGGB] (/base/soc/i2c/imx219)\n\
    Modes: 'SRGGB10_CSI2P' : 640x480 [206.65 fps - (1000, 752)/1280x960 crop]\n";
    let cams = parse_rpicam_list(out);
    assert_eq!(cams.len(), 1);
    let c = &cams[0];
    assert_eq!(c.name, "CSI-1 (imx219)");
    assert_eq!(c.camera_type, "csi");
    assert_eq!(c.device_path, "/dev/video1");
    assert_eq!((c.width, c.height), (3280, 2464));
    assert_eq!(c.capabilities, ["h264", "mjpeg"]);
    assert_eq!(
        serde_json::Value::Object(c.camera_match.clone()),
        serde_json::json!({"csi_sensor": "imx219", "csi_port": 1})
    );
}

/// A host with canned command output, per-node drivers and openability.
#[derive(Default)]
struct FakeHost {
    sys: Option<tempfile::TempDir>,
    outputs: HashMap<String, ProbeOutput>,
    dead: Vec<String>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            sys: Some(tempfile::tempdir().unwrap()),
            ..Default::default()
        }
    }
    fn out(mut self, argv: &[&str], success: bool, stdout: &str, stderr: &str) -> Self {
        self.outputs.insert(
            argv.join(" "),
            ProbeOutput {
                success,
                stdout: stdout.into(),
                stderr: stderr.into(),
            },
        );
        self
    }
    fn formats(self, node: &str, text: &str) -> Self {
        self.out(
            &["v4l2-ctl", "--list-formats-ext", "-d", node],
            true,
            text,
            "",
        )
    }
    /// Bind `node` to `driver` in the fake sysfs.
    fn driver(self, node: &str, driver: &str) -> Self {
        let root = self.sys_root().to_path_buf();
        let name = node.rsplit('/').next().unwrap();
        let dev = root.join("devices").join(name);
        let drv = root.join("bus/drivers").join(driver);
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::create_dir_all(&drv).unwrap();
        std::os::unix::fs::symlink(&drv, dev.join("driver")).unwrap();
        let class = root.join("class/video4linux").join(name);
        std::fs::create_dir_all(&class).unwrap();
        std::os::unix::fs::symlink(&dev, class.join("device")).unwrap();
        self
    }
}

impl CameraHost for FakeHost {
    fn run(&self, argv: &[&str], _timeout: Duration) -> Option<ProbeOutput> {
        self.outputs.get(&argv.join(" ")).cloned()
    }
    fn sys_root(&self) -> &Path {
        self.sys.as_ref().unwrap().path()
    }
    fn openable(&self, node: &str) -> bool {
        !self.dead.iter().any(|d| d == node)
    }
}

fn listed(host: FakeHost, list: &str) -> FakeHost {
    host.out(&["v4l2-ctl", "--list-devices"], true, list, "")
}

/// `(device_path, type, capabilities, width, height, fps)` per camera.
type Summary<'a> = (&'a str, &'a str, Vec<String>, u32, u32, f64);

fn summary(cams: &[DiscoveredCamera]) -> Vec<Summary<'_>> {
    cams.iter()
        .map(|c| {
            (
                c.device_path.as_str(),
                c.camera_type.as_str(),
                c.capabilities.clone(),
                c.width,
                c.height,
                c.fps,
            )
        })
        .collect()
}

fn by_driver() -> FakeHost {
    listed(FakeHost::new(), LIST_CSI_AND_UVC)
        .driver("/dev/video0", "sunxi-vin")
        .driver("/dev/video1", "sunxi-vin")
        .driver("/dev/video2", "uvcvideo")
        .driver("/dev/video4", "uvcvideo")
}

#[test]
fn types_capabilities_and_sizes_come_from_the_node() {
    let host = by_driver()
        .formats("/dev/video0", CSI_STEPWISE)
        .formats("/dev/video2", UVC_MJPEG_YUYV)
        .formats("/dev/video4", UVC_YUYV_ONLY);
    let cams = discover_v4l2(&host);
    assert_eq!(
        summary(&cams),
        [
            (
                "/dev/video0",
                "csi",
                vec!["nv12".into(), "nv21".into(), "yu12".into()],
                3840,
                2160,
                30.0
            ),
            (
                "/dev/video2",
                "usb",
                vec!["mjpeg".into(), "yuyv".into()],
                1920,
                1080,
                30.0
            ),
            ("/dev/video4", "usb", vec!["yuyv".into()], 640, 480, 30.0),
        ]
    );
    let d = serde_json::to_value(&cams[2]).unwrap();
    assert_eq!(d["fps"], 30.0);
    assert_eq!(d["type"], "usb");
    assert_eq!(d["hardware_role"], "camera");
    assert_eq!(
        d["formats"][0],
        serde_json::json!({"fourcc": "yuyv", "width": 640, "height": 480, "fps": [30.0]})
    );
    // Every field the sidecar carries, and it round-trips.
    let keys: Vec<_> = d.as_object().unwrap().keys().cloned().collect();
    let mut want = [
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
    ];
    want.sort_unstable();
    assert_eq!(keys, want);
    assert_eq!(
        serde_json::from_value::<DiscoveredCamera>(d).unwrap(),
        cams[2]
    );
}

#[test]
fn a_csi_node_with_no_sensor_is_not_a_camera() {
    let host = by_driver()
        .formats("/dev/video0", CSI_NO_SENSOR)
        .formats("/dev/video1", CSI_NO_SENSOR)
        .formats("/dev/video2", UVC_MJPEG_YUYV)
        .formats("/dev/video4", UVC_YUYV_ONLY);
    let cams = discover_v4l2(&host);
    let paths: Vec<_> = cams.iter().map(|c| c.device_path.as_str()).collect();
    assert_eq!(paths, ["/dev/video2", "/dev/video4"]);
    assert!(cams.iter().all(|c| c.camera_type == "usb"));
}

#[test]
fn a_uvc_camera_whose_formats_cannot_be_read_claims_none() {
    let host = listed(FakeHost::new(), LIST_CSI_AND_UVC).driver("/dev/video2", "uvcvideo");
    let cams = discover_v4l2(&host);
    let uvc = cams
        .iter()
        .find(|c| c.device_path == "/dev/video2")
        .unwrap();
    assert!(uvc.capabilities.is_empty() && uvc.formats.is_empty());
    assert_eq!((uvc.width, uvc.height), (0, 0));
}

#[test]
fn an_unknown_driver_keeps_the_name_filter() {
    // No driver readable: the sunxi block does not match the name filter, so
    // it is listed (as USB).
    let host = listed(FakeHost::new(), LIST_CSI_AND_UVC).formats("/dev/video0", UVC_YUYV_ONLY);
    let cams = discover_v4l2(&host);
    assert_eq!(cams[0].device_path, "/dev/video0");
    assert_eq!(cams[0].camera_type, "usb");
}

const C920: &str = "HD Pro Webcam C920 (usb-0000:00:14.0-1):\n\t/dev/video0\n\t/dev/video1\n\n";

#[test]
fn one_camera_per_block_named_from_the_block() {
    let cams = discover_v4l2(&listed(FakeHost::new(), C920));
    assert_eq!(cams.len(), 1);
    assert_eq!(cams[0].name, "HD Pro Webcam C920");
    assert_eq!(cams[0].device_path, "/dev/video0");
    assert_eq!(cams[0].camera_type, "usb");
}

#[test]
fn a_stale_node_is_dropped_and_its_sibling_tried() {
    let mut host = listed(FakeHost::new(), C920);
    host.dead = vec!["/dev/video0".into(), "/dev/video1".into()];
    assert!(discover_v4l2(&host).is_empty());
    host.dead = vec!["/dev/video0".into()];
    let cams = discover_v4l2(&host);
    assert_eq!(cams.len(), 1);
    assert_eq!(cams[0].device_path, "/dev/video1");
}

#[test]
fn a_failed_listing_still_yields_what_it_printed_and_a_missing_tool_nothing() {
    let host = FakeHost::new().out(&["v4l2-ctl", "--list-devices"], false, C920, "");
    assert_eq!(discover_v4l2(&host).len(), 1);
    assert!(discover_v4l2(&FakeHost::new()).is_empty());
    assert!(discover_csi(&FakeHost::new()).is_empty());
    let failed = FakeHost::new().out(
        &["rpicam-hello", "--list-cameras"],
        false,
        "",
        "0 : imx219 [3280x2464 10-bit RGGB]\n",
    );
    assert!(discover_csi(&failed).is_empty());
}

#[test]
fn pi_internal_devices_are_filtered() {
    let list = "bcm2835-codec-decode (platform:bcm2835-codec):\n\t/dev/video10\n\n\
bcm2835-isp (platform:bcm2835-isp):\n\t/dev/video13\n\n\
unicam (platform:fe801000.csi):\n\t/dev/video0\n\n\
rpi-hevc-dec (platform:rpi-hevc-dec):\n\t/dev/video19\n\n\
Logitech HD Pro Webcam C920 (usb-0000:00:14.0-1):\n\t/dev/video2\n\t/dev/video3\n\n";
    let cams = discover_v4l2(&listed(FakeHost::new(), list));
    let names: Vec<_> = cams.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Logitech HD Pro Webcam C920"]);
}

#[test]
fn csi_cameras_come_first_then_v4l2() {
    let host = listed(FakeHost::new(), C920).out(
        &["rpicam-hello", "--list-cameras"],
        true,
        "",
        "0 : imx219 [3280x2464 10-bit RGGB] (/base/soc/i2c/imx219)\n",
    );
    let cams = discover_with(&host);
    let kinds: Vec<_> = cams.iter().map(|c| c.camera_type.as_str()).collect();
    assert_eq!(kinds, ["csi", "usb"]);
}

#[test]
fn the_usb_fingerprint_reads_vid_pid_and_serial_up_the_tree() {
    let sys = tempfile::tempdir().unwrap();
    let usb_dev = sys.path().join("devices/1-1");
    let iface = usb_dev.join("1-1:1.0");
    std::fs::create_dir_all(&iface).unwrap();
    std::fs::write(usb_dev.join("idVendor"), "046D\n").unwrap();
    std::fs::write(usb_dev.join("idProduct"), "0825\n").unwrap();
    std::fs::write(usb_dev.join("serial"), "ABC123\n").unwrap();
    let class: PathBuf = sys.path().join("class/video4linux/video7");
    std::fs::create_dir_all(&class).unwrap();
    std::os::unix::fs::symlink(&iface, class.join("device")).unwrap();
    assert_eq!(
        serde_json::Value::Object(usb_match("/dev/video7", sys.path())),
        serde_json::json!({"usb": "046d:0825:ABC123"})
    );
    // No sysfs backing: an empty fingerprint, never an error.
    assert!(usb_match("/dev/video99", sys.path()).is_empty());
    assert_eq!(v4l2_driver("/dev/video99", sys.path()), None);
}
