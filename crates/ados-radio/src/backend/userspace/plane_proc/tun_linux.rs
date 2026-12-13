//! TUN and TAP devices for the tunnels that run over the radio driver: the
//! bind tunnel (IP over TUN) and the mesh carrier (Ethernet over TAP).

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

const IFF_TUN: i16 = 0x0001;
const IFF_TAP: i16 = 0x0002;
const IFF_NO_PI: i16 = 0x1000;
const TUNSETIFF: u64 = 0x4004_54ca;

/// `struct ifreq` for `TUNSETIFF`: the name, then the flags.
#[repr(C)]
struct IfReq {
    name: [u8; 16],
    flags: i16,
    _pad: [u8; 22],
}

/// Which kind of virtual interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// IP packets.
    Tun,
    /// Ethernet frames.
    Tap,
}

/// Create (or attach to) the interface `name`, non-blocking.
pub fn open(name: &str, kind: Kind) -> std::io::Result<File> {
    if name.len() >= 16 {
        return Err(std::io::Error::other(format!(
            "interface name {name:?} too long"
        )));
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open("/dev/net/tun")?;
    let kind_flag = match kind {
        Kind::Tun => IFF_TUN,
        Kind::Tap => IFF_TAP,
    };
    let mut req = IfReq {
        name: [0; 16],
        flags: kind_flag | IFF_NO_PI,
        _pad: [0; 22],
    };
    req.name[..name.len()].copy_from_slice(name.as_bytes());
    // SAFETY: TUNSETIFF reads and writes one `ifreq` the pointer refers to,
    // which outlives the call.
    let rc = unsafe { nix::libc::ioctl(file.as_raw_fd(), TUNSETIFF as _, &mut req) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

/// How long one `ip` call may take.
const IP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Run `ip <args>`; the error carries its stderr.
pub async fn ip(args: &[&str]) -> Result<(), String> {
    let out = ados_proc::Cmd::new("ip")
        .args(args)
        .output(IP_TIMEOUT)
        .await
        .into_text();
    if out.success() {
        Ok(())
    } else {
        Err(format!(
            "ip {}: {:?} {}",
            args.join(" "),
            out.code(),
            out.stderr().trim()
        ))
    }
}
