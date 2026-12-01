//! Free space for a payload before it is unpacked.

use std::path::Path;

use super::ArchiveError;

/// Room on the filesystem holding `dir` for `bytes` more.
#[cfg(unix)]
pub(crate) fn check_room(dir: &Path, bytes: u64, rel: &str) -> Result<(), ArchiveError> {
    let st = nix::sys::statvfs::statvfs(dir)
        .map_err(|e| ArchiveError(format!("payload {rel}: cannot read free space: {e}")))?;
    // The statvfs field widths differ by platform (u32 block counts on macOS).
    #[allow(clippy::useless_conversion)]
    let free = u64::from(st.blocks_available()).saturating_mul(u64::from(st.fragment_size()));
    if bytes > free {
        return Err(ArchiveError(format!(
            "payload {rel} declares {bytes} bytes; {free} are free"
        )));
    }
    Ok(())
}

/// Non-unix hosts skip the free-space probe; the write itself reports a full
/// disk.
#[cfg(not(unix))]
pub(crate) fn check_room(_dir: &Path, _bytes: u64, _rel: &str) -> Result<(), ArchiveError> {
    Ok(())
}
