//! What is on this host's serial ports: a flight controller by its USB
//! vendor, and a GNSS receiver by listening on a port nobody uses.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::host::{names, trimmed, Host};
use crate::routes::setup::Config;

/// Where a flight controller shows up.
const FC_PORTS: [&str; 6] = [
    "ttyACM0", "ttyACM1", "ttyUSB0", "ttyUSB1", "serial0", "ttyAMA0",
];

/// USB vendors of autopilot boards: pid.codes, STMicroelectronics, OpenMoko,
/// 3D Robotics, Hex, Holybro and mRobotics.
const FC_VENDORS: [u16; 7] = [0x1209, 0x0483, 0x1D50, 0x26AC, 0x2DAE, 0x3162, 0x35A4];

/// Where a GNSS receiver on the header shows up.
const GNSS_PORTS: [&str; 8] = [
    "ttyAMA0", "ttyAMA1", "ttyAMA2", "ttyS0", "ttyS1", "ttyS2", "serial1", "serial2",
];

/// How long the GNSS check listens in all, and at least on each port.
const GNSS_LISTEN: Duration = Duration::from_secs(2);
const GNSS_LISTEN_MIN: Duration = Duration::from_millis(150);

/// A USB serial device where a flight controller connects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FcPort {
    /// Its vendor makes autopilots.
    Autopilot,
    /// Some other USB serial device.
    Other,
}

impl Host {
    /// The first USB serial device on a flight-controller port. A UART of the
    /// board itself is no evidence: it is there whether or not anything is
    /// wired to it.
    pub fn fc_port(&self) -> Option<FcPort> {
        FC_PORTS
            .iter()
            .filter(|port| self.dev.join(port).exists())
            .find_map(|port| self.usb_vendor(port))
            .map(|vendor| {
                if FC_VENDORS.contains(&vendor) {
                    FcPort::Autopilot
                } else {
                    FcPort::Other
                }
            })
    }

    /// The USB vendor behind a tty: its `device` link is the USB interface,
    /// whose parent is the device.
    fn usb_vendor(&self, tty: &str) -> Option<u16> {
        let link = self.sys.join("class/tty").join(tty).join("device");
        let interface = std::fs::canonicalize(link).ok()?;
        let id = trimmed(&interface.parent()?.join("idVendor"))?;
        u16::from_str_radix(&id, 16).ok()
    }

    /// Ports a GNSS receiver may be on that nothing can be using: not a
    /// flight-controller port, not assigned by the config, and not open in any
    /// process. Opening a port reprograms its line speed, so when any of that
    /// cannot be established the answer is none.
    fn free_gnss_ports(&self, config: &Config) -> Vec<PathBuf> {
        let real = |port: &&str| std::fs::canonicalize(self.dev.join(port)).ok();
        let fc: BTreeSet<PathBuf> = FC_PORTS.iter().filter_map(real).collect();
        let claimed = config_claims(config);
        let mut free: BTreeSet<PathBuf> = GNSS_PORTS.iter().filter_map(real).collect();
        free.retain(|p| !fc.contains(p) && !claimed.contains(p));
        if free.is_empty() {
            return Vec::new();
        }
        match self.held_open(&free) {
            Some(held) => free.difference(&held).cloned().collect(),
            None => Vec::new(),
        }
    }

    /// The `ports` some other process has open. `None` when that cannot be
    /// established: no procfs, or a process whose descriptors are unreadable.
    fn held_open(&self, ports: &BTreeSet<PathBuf>) -> Option<BTreeSet<PathBuf>> {
        std::fs::read_dir(&self.proc).ok()?;
        let own = std::process::id().to_string();
        let mut held = BTreeSet::new();
        for pid in names(&self.proc) {
            if pid == own || !pid.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let fds = match std::fs::read_dir(self.proc.join(&pid).join("fd")) {
                Ok(fds) => fds,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return None,
                // It exited between the listing and the read.
                Err(_) => continue,
            };
            let targets = fds
                .flatten()
                .filter_map(|fd| std::fs::read_link(fd.path()).ok());
            held.extend(targets.filter(|t| ports.contains(t)));
        }
        Some(held)
    }

    /// Whether a free port carries GNSS output: one at 9600 baud, the rate a
    /// receiver starts at. Blocking, for up to [`GNSS_LISTEN`].
    pub(crate) fn hears_gnss(&self, config: &Config) -> bool {
        let ports = self.free_gnss_ports(config);
        let each = (GNSS_LISTEN / ports.len().max(1) as u32).max(GNSS_LISTEN_MIN);
        ports.iter().any(|port| is_gnss(&listen(port, each)))
    }
}

/// The serial devices the config gives to a service, resolved.
fn config_claims(config: &Config) -> BTreeSet<PathBuf> {
    ["/mavlink/serial_port", "/radio/crsf/device"]
        .iter()
        .map(|pointer| config.text(pointer))
        .filter(|port| port.starts_with('/'))
        .map(|port| std::fs::canonicalize(port).unwrap_or_else(|_| PathBuf::from(port)))
        .collect()
}

/// Whether `bytes` carry the start of an NMEA sentence or a UBX frame.
fn is_gnss(bytes: &[u8]) -> bool {
    const TALKERS: [&[u8]; 5] = [b"$GP", b"$GN", b"$GL", b"$GA", b"$GB"];
    bytes.windows(3).any(|w| TALKERS.contains(&w)) || bytes.windows(2).any(|w| w == b"\xb5\x62")
}

/// Up to 256 bytes from `port` at 9600 baud within `timeout`, held
/// exclusively and released before this returns.
#[cfg(target_os = "linux")]
fn listen(port: &Path, timeout: Duration) -> Vec<u8> {
    use nix::fcntl::{Flock, FlockArg};
    use nix::poll::{poll, PollFd, PollFlags};
    use nix::sys::termios::{self, BaudRate, ControlFlags, SetArg};
    use std::io::Read;
    use std::os::fd::AsFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::Instant;

    let mut got = Vec::new();
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NOCTTY | nix::libc::O_NONBLOCK)
        .open(port);
    let Ok(file) = opened else {
        return got;
    };
    // Every serial opener on this node takes this lock.
    let Ok(mut file) = Flock::lock(file, FlockArg::LockExclusiveNonblock) else {
        return got;
    };
    let raw_9600 = |file: &std::fs::File| -> nix::Result<()> {
        let mut t = termios::tcgetattr(file)?;
        termios::cfmakeraw(&mut t);
        termios::cfsetspeed(&mut t, BaudRate::B9600)?;
        t.control_flags |= ControlFlags::CLOCAL | ControlFlags::CREAD;
        t.control_flags &= !ControlFlags::CRTSCTS;
        termios::tcsetattr(file, SetArg::TCSANOW, &t)
    };
    if raw_9600(&file).is_err() {
        return got;
    }
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 256];
    while got.len() < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let ms = u16::try_from(left.as_millis()).unwrap_or(u16::MAX).max(1);
        match poll(&mut [PollFd::new(file.as_fd(), PollFlags::POLLIN)], ms) {
            Ok(n) if n > 0 => {}
            Err(nix::errno::Errno::EINTR) => continue,
            _ => break,
        }
        match file.read(&mut buf) {
            Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            _ => break,
        }
    }
    got
}

#[cfg(not(target_os = "linux"))]
fn listen(_port: &Path, _timeout: Duration) -> Vec<u8> {
    Vec::new()
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::host::tests::{empty, put};
    use super::*;
    use std::os::unix::fs::symlink;

    /// A tty whose USB device has `vendor`.
    fn usb_tty(host: &Host, name: &str, vendor: &str) {
        put(host.dev.join(name), "");
        let device = host.sys.join("devices/1-1");
        std::fs::create_dir_all(device.join("1-1:1.0")).unwrap();
        put(device.join("idVendor"), vendor);
        let tty = host.sys.join("class/tty").join(name);
        std::fs::create_dir_all(&tty).unwrap();
        symlink(device.join("1-1:1.0"), tty.join("device")).unwrap();
    }

    #[test]
    fn a_flight_controller_is_told_by_its_usb_vendor() {
        let (_dir, host) = empty();
        assert_eq!(host.fc_port(), None);
        // The board's own UART says nothing.
        put(host.dev.join("ttyAMA0"), "");
        assert_eq!(host.fc_port(), None);
        usb_tty(&host, "ttyUSB0", "10c4\n");
        assert_eq!(host.fc_port(), Some(FcPort::Other));
        let (_dir, host) = empty();
        usb_tty(&host, "ttyACM0", "1209\n");
        assert_eq!(host.fc_port(), Some(FcPort::Autopilot));
    }

    fn process_holding(host: &Host, target: &Path) {
        let fds = host.proc.join("4000000/fd");
        std::fs::create_dir_all(&fds).unwrap();
        symlink(target, fds.join("3")).unwrap();
    }

    #[test]
    fn a_port_in_use_is_never_listened_on() {
        let (_dir, host) = empty();
        put(host.dev.join("ttyS1"), "");
        put(host.dev.join("ttyS2"), "");
        let port = |n: &str| std::fs::canonicalize(host.dev.join(n)).unwrap();
        let config = Config::of("");
        assert_eq!(
            host.free_gnss_ports(&config),
            [port("ttyS1"), port("ttyS2")]
        );
        // Assigned to the flight controller through an alias.
        symlink(port("ttyS2"), host.dev.join("fc-alias")).unwrap();
        let alias = host.dev.join("fc-alias");
        let config = Config::of(&format!("mavlink:\n  serial_port: {}\n", alias.display()));
        assert_eq!(host.free_gnss_ports(&config), [port("ttyS1")]);
        process_holding(&host, &port("ttyS1"));
        assert!(host.free_gnss_ports(&config).is_empty());
    }

    #[test]
    fn without_a_process_list_nothing_is_listened_on() {
        let (_dir, mut host) = empty();
        put(host.dev.join("ttyS1"), "");
        host.proc = host.proc.join("absent");
        assert!(host.free_gnss_ports(&Config::of("")).is_empty());
    }

    #[test]
    fn a_flight_controller_port_is_not_a_gnss_port() {
        let (_dir, host) = empty();
        put(host.dev.join("ttyAMA0"), "");
        assert!(host.free_gnss_ports(&Config::of("")).is_empty());
    }

    #[test]
    fn gnss_output_is_told_by_its_framing() {
        assert!(is_gnss(b"xx$GNGGA,1"));
        assert!(is_gnss(b"\x00\xb5\x62\x01"));
        assert!(!is_gnss(b"$PSTM hello"));
        assert!(!is_gnss(b""));
    }
}
