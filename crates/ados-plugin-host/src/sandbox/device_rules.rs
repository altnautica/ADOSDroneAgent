//! The device-capability table: which cgroup device rules each grant unlocks.

use super::GPU_CAP;

/// One device capability and the cgroup device rules it unlocks.
///
/// A `char-<name>` entry is a systemd device-node *group* name (the
/// `/proc/devices` name), so the rule covers every minor the kernel enumerates
/// — `char-i2c` matches `/dev/i2c-0` through `/dev/i2c-N` without the renderer
/// having to know how many buses a board exposes. An entry naming a `/dev`
/// path matches that one node; it is used where a driver registers as a misc
/// device or under a name that differs between driver releases.
pub const DEVICE_CAP_RULES: &[(&str, &[&str])] = &[
    // A UART plugin may be handed a USB serial adapter, a native UART (`ttyS`
    // on most SoCs, `ttyAMA` on the Raspberry Pi's PL011, `ttyAS` on Allwinner
    // BSP kernels), or a CDC ACM modem;
    // all are the same grant to an operator. The bare `tty` group (major 4's
    // virtual consoles) is never opened, and the flight controller's own port
    // is masked separately (see [`fc_port_exclusion`]).
    (
        "hardware.uart",
        &[
            "char-ttyUSB rw",
            "char-ttyACM rw",
            "char-ttyS rw",
            "char-ttyAMA rw",
            "char-ttyAS rw",
        ],
    ),
    ("hardware.i2c", &["char-i2c rw"]),
    ("hardware.spi", &["char-spidev rw"]),
    ("hardware.gpio", &["char-gpiochip rw"]),
    // Raw bulk transfers go through the usbfs character devices under
    // /dev/bus/usb.
    ("hardware.usb", &["char-usb_device rw"]),
    ("hardware.usb.uvc", &["char-video4linux rw"]),
    // A CSI capture path is V4L2 plus, on the Rockchip and Broadcom ISPs, a DRM
    // render node for the buffer allocator. The DRM driver registers major 226
    // as `drm`.
    (
        "hardware.camera.csi",
        &["char-video4linux rw", "char-drm rw"],
    ),
    // GPU and neural accelerators: DRM card/render nodes (which also carry a
    // DRM-based RKNPU), the Mali kbase and legacy RKNPU misc nodes, and the
    // NVIDIA control, device, UVM and modeset nodes.
    (
        GPU_CAP,
        &[
            "char-drm rw",
            "/dev/mali0 rw",
            "/dev/rknpu rw",
            "/dev/nvidiactl rw",
            "/dev/nvidia0 rw",
            "/dev/nvidia-uvm rw",
            "/dev/nvidia-uvm-tools rw",
            "/dev/nvidia-modeset rw",
            "char-nvidia-frontend rw",
            "char-nvidia-uvm rw",
        ],
    ),
];
