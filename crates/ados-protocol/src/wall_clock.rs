//! Whether the wall clock can be trusted as a calendar.
//!
//! A board without a battery-backed clock boots at the kernel build date or at
//! the last saved time, and only steps to the real date once a time source is
//! reached. Until then nothing may be deleted, reset or expired by date.

/// Whether this boot's wall clock has been set from a time source.
///
/// On Linux: systemd-timesyncd's marker, or a kernel clock some time daemon
/// (chrony, ntpd) is keeping, which is what `timedatectl` reports as
/// `NTPSynchronized`. Both are one cheap call, with no subprocess.
#[cfg(target_os = "linux")]
pub fn established() -> bool {
    /// Written by systemd-timesyncd once it has acquired a reference.
    const TIMESYNC_MARKER: &str = "/run/systemd/timesync/synchronized";
    std::path::Path::new(TIMESYNC_MARKER).is_file() || kernel_synchronised()
}

/// Off Linux the host sets its clock before anything runs.
#[cfg(not(target_os = "linux"))]
pub fn established() -> bool {
    true
}

/// Whether the kernel's estimate of the clock's maximum error is below its
/// 16 s ceiling: it sits at the ceiling from boot until a time daemon
/// disciplines the clock.
#[cfg(target_os = "linux")]
fn kernel_synchronised() -> bool {
    const MAX_ERROR_US: i64 = 16_000_000;
    // SAFETY: an all-zero `timex` is valid and, with `modes` 0, asks for a read.
    let mut t: nix::libc::timex = unsafe { std::mem::zeroed() };
    // SAFETY: `t` is a live, exclusively borrowed `timex`.
    let state = unsafe { nix::libc::adjtimex(&mut t) };
    #[allow(clippy::unnecessary_cast)] // `c_long` is 32 bits on a 32-bit target.
    let max_error = t.maxerror as i64;
    state >= 0 && max_error < MAX_ERROR_US
}
