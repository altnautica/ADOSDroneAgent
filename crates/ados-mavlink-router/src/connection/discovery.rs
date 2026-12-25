//! FC port discovery and the transport open.

use super::*;

impl FcConnection {
    /// Open the transport `mavlink.source` names (see
    /// [`MavlinkConfig::fc_target`]). A configured target that
    /// starts with `tcp:` or `udp:` opens a network MAVLink transport; otherwise
    /// the serial discovery + baud-probe path runs. Returns the read/write halves
    /// plus the port label and (serial only) baud on success, and records in
    /// `opened_unproven` whether the link was opened without probe evidence.
    pub(super) async fn open(&self) -> Option<(BoxedReadHalf, BoxedWriteHalf, String, u32)> {
        self.opened_unproven.store(false, Ordering::Relaxed);
        // MAVLink-over-ELRS ingest: a resolved source REPLACES the configured
        // port and discovery entirely. `radio.crsf.mode: mavlink` is the
        // operator's explicit statement that the RC module is the MAVLink
        // bearer (the same precedence the pin already wins over a
        // contradictory `mavlink.serial_port` in RC mode), and falling
        // through on an open failure would latch some other port while the
        // module sat unused. A failed open is a failed attempt: the run
        // loop's backoff owns the retry and the `source_unreachable` hint
        // names the cause. No CRSF is parsed on this lane — the module
        // firmware owns the air protocol; the host side is plain MAVLink
        // bytes through the ordinary read loop and its heartbeat gate.
        if let Some(src) = self.cfg.crsf_mavlink_source() {
            return match src {
                CrsfMavlinkSource::Serial { device } => {
                    let device = device.to_string();
                    match open_serial(&device, CRSF_MAVLINK_BAUD) {
                        Some(stream) => Some(split_serial(stream, device, CRSF_MAVLINK_BAUD)),
                        None => {
                            tracing::warn!(device = %device, "fc_crsf_mavlink_serial_open_failed");
                            None
                        }
                    }
                }
                CrsfMavlinkSource::BackpackUdp { port } => open_udp_listen(port).await,
            };
        }

        // SITL / network transport: detected from the configured connection
        // string, never from serial discovery (baud is not meaningful here).
        let configured = self.cfg.fc_target();
        if let Some(spec) = parse_net_spec(configured) {
            return self.open_net(spec).await;
        }

        let candidates = self.without_lidar(self.candidate_ports()).await;
        // A configured baud skips the probe.
        if self.cfg.baud_rate != 0 && !configured.is_empty() {
            for cand in candidates {
                if let Some(stream) = open_serial(&cand.name, self.cfg.baud_rate) {
                    return Some(split_serial(stream, cand.name, self.cfg.baud_rate));
                }
            }
            return None;
        }

        // Pass 1: probe EVERY candidate, best-ranked first (see
        // `candidate_ports`), before any port is opened on a guess. A port that
        // stayed silent is set aside rather than opened, so an idle onboard
        // UART that enumerates ahead of the FC can never latch the router
        // while the FC sits unprobed behind it.
        let sole = candidates.len() == 1;
        let mut silent: Vec<(FcCandidate, bool)> = Vec::new();
        for cand in candidates {
            // Whether the sweep heard a talking FC (MAVLink or MSP) on this
            // port, even if the follow-up open failed.
            let mut sweep_heard_fc = false;
            for &baud in BAUD_CANDIDATES {
                match probe_baud(&cand.name, baud).await {
                    ProbeOutcome::Heartbeat => {
                        sweep_heard_fc = true;
                        if let Some(stream) = open_serial(&cand.name, baud) {
                            return Some(split_serial(stream, cand.name, baud));
                        }
                    }
                    ProbeOutcome::Msp => {
                        // The FC is emitting MSP, not MAVLink — no baud will yield
                        // a HEARTBEAT. Open here so the read loop surfaces the
                        // msp_detected hint, and stop sweeping the remaining bauds.
                        sweep_heard_fc = true;
                        if let Some(stream) = open_serial(&cand.name, baud) {
                            return Some(split_serial(stream, cand.name, baud));
                        }
                        break;
                    }
                    ProbeOutcome::None => {}
                }
            }
            silent.push((cand, sweep_heard_fc));
        }

        // Pass 2: nothing proved itself, so open on a guess only where a guess
        // is reasonable — the sole candidate, or a USB one (an FC's USB-CDC
        // port, or a Betaflight / iNav board that stays silent until a ground
        // station polls it). The link it yields is unproven: `run` closes it
        // if it shows no HEARTBEAT and no MSP within `UNPROVEN_LINK_TIMEOUT`.
        let eligible: Vec<(FcCandidate, bool)> = silent
            .into_iter()
            .filter(|(cand, _)| fallback_open_allowed(sole, cand))
            .collect();
        let eligible_count = eligible.len();
        for (idx, (cand, sweep_heard_fc)) in eligible.into_iter().enumerate() {
            // A silent port behind a known RC-bridge USB id (CP2102 / CH340 /
            // ESP32-S3 — the bridges an ExpressLRS TX module enumerates behind)
            // is skipped by the no-evidence fallback open ONLY when the RC lane
            // is genuinely in play as an UNPINNED `crsf_rc` module — the one case
            // where a silent bridge candidate is more likely the RC transmitter
            // than the flight controller (a pinned module is already removed by
            // `candidate_ports`, and a `mavlink`-mode module is the FC carrier we
            // WANT to open). The skip is otherwise fatal to a budget MSP flight
            // controller: `probe_baud` is listen-only and a Betaflight / iNav FC
            // is SILENT until the GCS polls it, so `sweep_heard_fc` is always
            // false for a silent MSP FC, and an ungated skip would strand it (it
            // never opens, so `fcReachable` never goes true). The last remaining
            // eligible candidate is never skipped for the same reason — better
            // to try it than to guarantee no FC.
            let is_last = idx + 1 == eligible_count;
            if !sweep_heard_fc && self.skip_silent_bridge_candidate(cand.usb, is_last) {
                if let Some((vid, pid)) = cand.usb {
                    tracing::info!(
                        port = %cand.name,
                        vid = format_args!("{vid:04x}"),
                        pid = format_args!("{pid:04x}"),
                        "silent_rc_bridge_fallback_skipped"
                    );
                }
                continue;
            }
            // Last-ditch: open at the fallback baud without a positive probe.
            if let Some(stream) = open_serial(&cand.name, BAUD_FALLBACK) {
                self.opened_unproven.store(true, Ordering::Relaxed);
                return Some(split_serial(stream, cand.name, BAUD_FALLBACK));
            }
        }
        None
    }

    /// Open a TCP or UDP MAVLink transport for SITL. TCP connects to the peer;
    /// UDP binds a local socket and connects it to the peer so plain send/recv
    /// reach it. Baud is reported as 0 for network transports.
    pub(super) async fn open_net(
        &self,
        spec: NetSpec,
    ) -> Option<(BoxedReadHalf, BoxedWriteHalf, String, u32)> {
        match spec {
            NetSpec::Tcp(addr) => match TcpStream::connect(&addr).await {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    let (rd, wr) = tokio::io::split(stream);
                    let label = format!("tcp:{addr}");
                    tracing::info!(addr = %addr, "fc_tcp_connecting");
                    Some((Box::pin(rd), Box::pin(wr), label, 0))
                }
                Err(e) => {
                    tracing::warn!(addr = %addr, error = %e, "fc_tcp_connect_failed");
                    None
                }
            },
            NetSpec::Udp(addr) => {
                let sock = match UdpSocket::bind(("0.0.0.0", 0)).await {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(error = %e, "fc_udp_bind_failed");
                        return None;
                    }
                };
                if let Err(e) = sock.connect(&addr).await {
                    tracing::warn!(addr = %addr, error = %e, "fc_udp_connect_failed");
                    return None;
                }
                let sock = std::sync::Arc::new(sock);
                let (rd, wr) = tokio::io::split(UdpAdapter { sock: sock.clone() });
                let label = format!("udp:{addr}");
                tracing::info!(addr = %addr, "fc_udp_bound");
                Some((Box::pin(rd), Box::pin(wr), label, 0))
            }
        }
    }

    /// The RC lane is opted in as a plain RC transmitter (`crsf_rc`) with no
    /// pinned device and no module ports — the only configuration where a
    /// silent, RC-bridge-VID serial candidate might actually be the RC module
    /// rather than a flight controller. A pinned module is already removed by
    /// [`Self::candidate_ports`], and a `mavlink`-mode module is the FC carrier
    /// this router WANTS to open, so both sit outside this case. A DISABLED lane
    /// is never in play at all.
    pub(super) fn crsf_rc_lane_unpinned(&self) -> bool {
        self.cfg.crsf_enabled && self.cfg.crsf_mode == "crsf_rc" && self.crsf_pins().is_empty()
    }

    /// Every serial device the opted-in CRSF lane owns: the legacy device pin
    /// plus each module port. Empty while the lane is disabled — a stale pin
    /// from a disabled lane names nothing this router must avoid.
    pub(super) fn crsf_pins(&self) -> Vec<&str> {
        if !self.cfg.crsf_enabled {
            return Vec::new();
        }
        std::iter::once(self.cfg.crsf_device.as_str())
            .chain(self.cfg.crsf_module_ports.iter().map(String::as_str))
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect()
    }

    /// Whether a silent serial candidate (no heartbeat / MSP on the passive baud
    /// sweep) should be skipped by the last-ditch fallback open because it is
    /// most likely an unpinned `crsf_rc` RC transmitter module.
    ///
    /// True only when the RC lane is an unpinned `crsf_rc` lane
    /// ([`Self::crsf_rc_lane_unpinned`]), the candidate is behind a known
    /// RC-bridge USB id, AND it is not the sole/last remaining candidate. The
    /// last-candidate exemption and the lane gate are the safety valves: a
    /// silent MSP flight controller (Betaflight / iNav stays silent until the
    /// GCS polls it) leaves no sweep evidence either, so an over-eager skip
    /// would strand a real FC and leave `fcReachable` false forever.
    pub(super) fn skip_silent_bridge_candidate(
        &self,
        usb: Option<(u16, u16)>,
        is_last: bool,
    ) -> bool {
        if is_last || !self.crsf_rc_lane_unpinned() {
            return false;
        }
        matches!(usb, Some((vid, pid)) if is_rc_bridge_usb_id(vid, pid))
    }

    /// The serial ports the FC link may open, best candidate first (see
    /// [`candidate_rank`]). Every CRSF lane device ([`Self::crsf_pins`]: the
    /// `radio.crsf.device` pin and each `radio.crsf.modules[].port`) is
    /// excluded on BOTH paths — an RC transmitter module's port must never be
    /// opened or baud-swept by the router, even when the FC port is
    /// (mis)configured to the same node — but ONLY while the CRSF lane is opted
    /// in (`radio.crsf.enabled`): a stale pin left over from a DISABLED lane
    /// must never drop the flight controller. A sensor hub ([`is_sensor_hub`]) is
    /// never an FC candidate: its port belongs to the sensor-hub service. A
    /// kernel console UART (every `console=` on the kernel command line) is
    /// dropped from the enumerated list too: it speaks boot messages and a
    /// login prompt, never MAVLink. The rig's LiDAR port is dropped after this,
    /// by [`Self::without_lidar`].
    pub(super) fn candidate_ports(&self) -> Vec<FcCandidate> {
        let crsf_pins = self.crsf_pins();
        let is_crsf = |port: &str| crsf_pins.iter().any(|pin| same_device(port, pin));
        let configured = self.cfg.fc_target();
        if !configured.is_empty() {
            if is_crsf(configured) {
                tracing::warn!(
                    port = %configured,
                    "fc_serial_port_is_the_pinned_crsf_device_no_fc_candidates"
                );
                return Vec::new();
            }
            return vec![FcCandidate {
                name: configured.to_string(),
                usb: None,
            }];
        }
        let consoles =
            kernel_console_ports(&std::fs::read_to_string("/proc/cmdline").unwrap_or_default());
        let mut candidates: Vec<FcCandidate> = match tokio_serial::available_ports() {
            Ok(ports) => ports
                .into_iter()
                .filter(|p| is_candidate_port(&p.port_type, &p.port_name))
                .filter(|p| {
                    !matches!(&p.port_type, tokio_serial::SerialPortType::UsbPort(info)
                        if is_sensor_hub(info.vid, info.pid))
                })
                .filter(|p| !is_crsf(&p.port_name))
                .filter(|p| !consoles.contains(&p.port_name))
                .map(|p| FcCandidate {
                    usb: match &p.port_type {
                        tokio_serial::SerialPortType::UsbPort(info) => Some((info.vid, info.pid)),
                        _ => None,
                    },
                    name: p.port_name,
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        let listed: Vec<String> = candidates.iter().map(|c| c.name.clone()).collect();
        let dev_nodes = std::fs::read_dir("/dev")
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok()?.file_name().into_string().ok())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        candidates.extend(
            unlisted_soc_uarts(&dev_nodes, &listed, &consoles)
                .into_iter()
                .filter(|name| !is_crsf(name))
                .map(|name| FcCandidate { name, usb: None }),
        );
        // Stable: equal ranks keep the enumeration order.
        candidates.sort_by_key(candidate_rank);
        candidates
    }
}

/// SoC UART families the serial enumeration never lists. Without libudev it
/// keeps only ports whose sysfs parent is a USB, PCI, PnP, AMBA or serial-base
/// device, and an Allwinner BSP kernel's `ttyAS*` UARTs hang off the plain
/// platform bus, so a flight controller wired to one was never probed.
const UNLISTED_SOC_UART_PREFIXES: &[&str] = &["ttyAS"];

/// The `/dev` nodes (`dev_nodes`, bare names) of the SoC UART families the
/// enumeration skips, as `/dev/<name>`, minus any already `listed` and every
/// kernel console, sorted.
pub(super) fn unlisted_soc_uarts(
    dev_nodes: &[String],
    listed: &[String],
    consoles: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = dev_nodes
        .iter()
        .filter(|n| {
            UNLISTED_SOC_UART_PREFIXES.iter().any(|p| {
                n.strip_prefix(p).is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
            })
        })
        .map(|n| format!("/dev/{n}"))
        .filter(|p| !listed.contains(p) && !consoles.contains(p))
        .collect();
    out.sort();
    out
}

/// The device nodes the kernel command line names as consoles: each
/// `console=<name>[,options]` becomes `/dev/<name>`.
pub(super) fn kernel_console_ports(cmdline: &str) -> Vec<String> {
    cmdline
        .split_whitespace()
        .filter_map(|tok| tok.strip_prefix("console="))
        .filter_map(|v| v.split(',').next())
        .filter(|name| !name.is_empty())
        .map(|name| format!("/dev/{name}"))
        .collect()
}

/// A serial candidate for the FC link: the device path plus, when it came from
/// USB enumeration, the backing USB id. The pinned-port path carries no id (an
/// explicitly configured FC port is opened as configured, no vendor gating).
pub(super) struct FcCandidate {
    pub(super) name: String,
    pub(super) usb: Option<(u16, u16)>,
}

/// USB vendor ids flight controllers enumerate under: pid.codes (ArduPilot
/// ChibiOS boards), 3D Robotics (PX4 / Pixhawk), CubePilot, Holybro, and
/// STMicroelectronics (the STM32 virtual COM port Betaflight, iNav and many
/// ArduPilot boards present).
pub(super) const FC_USB_VENDORS: [u16; 5] = [0x1209, 0x26AC, 0x2DAE, 0x3162, 0x0483];

/// Whether a USB id is the sensor hub. Its vendor (pid.codes) is also the
/// ArduPilot boards' vendor, so it is matched on the full id.
pub(super) fn is_sensor_hub(vid: u16, pid: u16) -> bool {
    ados_hal_probe::bindings::parse_vid_pid(ados_hal_probe::bindings::SENSOR_HUB_VID_PID)
        == Some((vid, pid))
}

/// Probe order for discovered serial candidates, lowest first: a USB device
/// from a known flight-controller vendor, then any USB CDC-ACM port (the class
/// an FC's native USB presents), then other USB serial bridges, then onboard
/// UARTs. Onboard UARTs come last because an idle console, GPS or modem UART
/// is the most common silent port on a companion computer.
pub(super) fn candidate_rank(cand: &FcCandidate) -> u8 {
    let acm = cand.name.contains("ttyACM") || cand.name.contains("usbmodem");
    match cand.usb {
        Some((vid, _)) if FC_USB_VENDORS.contains(&vid) => 0,
        _ if acm => 1,
        Some(_) => 2,
        None => 3,
    }
}

/// Whether a candidate that stayed silent through the whole baud sweep may be
/// opened anyway at the fallback baud: only when it is the sole candidate, or
/// a USB device. An onboard UART among several candidates is never opened on
/// a guess.
pub(super) fn fallback_open_allowed(sole: bool, cand: &FcCandidate) -> bool {
    sole || cand.usb.is_some()
}

#[cfg(test)]
mod tests {
    use super::{kernel_console_ports, unlisted_soc_uarts};

    #[test]
    fn kernel_console_ports_reads_every_console_arg() {
        let cmdline = "root=UUID=x console=ttyAS0,115200n8 earlyprintk=sunxi-uart,0x2500000 quiet console=tty1";
        assert_eq!(
            kernel_console_ports(cmdline),
            vec!["/dev/ttyAS0".to_string(), "/dev/tty1".to_string()]
        );
        assert!(kernel_console_ports("").is_empty());
    }

    #[test]
    fn an_allwinner_fc_uart_the_enumeration_skips_is_still_a_candidate() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // An A733 /dev: the console ttyAS0, the FC on ttyAS2, unrelated nodes.
        let dev = names(&[
            "ttyAS2", "ttyAS0", "tty1", "ttyASX", "ttyAS", "null", "video0",
        ]);
        assert_eq!(
            unlisted_soc_uarts(&dev, &[], &names(&["/dev/ttyAS0", "/dev/tty1"])),
            ["/dev/ttyAS2"]
        );
        // A port the enumeration already listed is not added twice.
        assert!(
            unlisted_soc_uarts(&dev, &names(&["/dev/ttyAS2"]), &names(&["/dev/ttyAS0"])).is_empty()
        );
    }
}
