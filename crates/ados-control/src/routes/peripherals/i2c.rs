//! Whether a device answers on an I2C bus.

use std::path::Path;

/// Whether any of `addresses` acknowledges a one-byte read on the bus `node`.
/// Any error is "no device".
#[cfg(target_os = "linux")]
pub fn answers(node: &Path, addresses: &[u16]) -> bool {
    use std::io::Read;
    use std::os::fd::AsRawFd;

    /// Binds the fd's reads to one 7-bit address. The request arg type differs
    /// across libc flavours, so it is cast at the call.
    const I2C_SLAVE: u32 = 0x0703;

    let bus = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(node);
    let Ok(mut bus) = bus else {
        return false;
    };
    addresses.iter().any(|&address| {
        // SAFETY: I2C_SLAVE takes the address as an integer argument, and the
        // fd is an open device this function owns.
        let bound = unsafe {
            nix::libc::ioctl(
                bus.as_raw_fd(),
                I2C_SLAVE as _,
                nix::libc::c_int::from(address),
            )
        };
        bound >= 0 && bus.read_exact(&mut [0u8]).is_ok()
    })
}

#[cfg(not(target_os = "linux"))]
pub fn answers(_node: &Path, _addresses: &[u16]) -> bool {
    false
}
