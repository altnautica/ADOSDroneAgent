//! What a ground bind hands the drone: a gzip-compressed POSIX tar holding
//! `drone.key` and `checksum.txt` (one `sha1sum` line per member), in base64
//! without line breaks. The drone's bind server checks the checksums, then
//! installs the members it finds.

use std::io::Write;

use base64::Engine;
use sha1::{Digest, Sha1};

pub const DRONE_KEY: &str = "drone.key";
pub const CHECKSUMS: &str = "checksum.txt";
const BLOCK: usize = 512;

/// The base64 the `BIND` line carries for `drone_key`, members stamped
/// `mtime` (seconds since the epoch).
pub fn encode(drone_key: &[u8], mtime: u64) -> String {
    let tar = tar(&members(drone_key), mtime);
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    // Writing into a Vec cannot fail.
    gz.write_all(&tar).expect("in-memory gzip");
    let gz = gz.finish().expect("in-memory gzip");
    base64::engine::general_purpose::STANDARD.encode(gz)
}

/// The members in archive order: `drone.key`, then `checksum.txt` covering it.
pub fn members(drone_key: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    let sum: String = Sha1::digest(drone_key)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    vec![
        (DRONE_KEY, drone_key.to_vec()),
        (CHECKSUMS, format!("{sum}  {DRONE_KEY}\n").into_bytes()),
    ]
}

/// A POSIX ustar archive of regular files under `./`.
pub fn tar(members: &[(&str, Vec<u8>)], mtime: u64) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in members {
        out.extend_from_slice(&header(&format!("./{name}"), data.len() as u64, mtime));
        out.extend_from_slice(data);
        out.resize(out.len() + (BLOCK - data.len() % BLOCK) % BLOCK, 0);
    }
    out.resize(out.len() + 2 * BLOCK, 0);
    out
}

fn header(name: &str, size: u64, mtime: u64) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    let mut put = |off: usize, v: &[u8]| h[off..off + v.len()].copy_from_slice(v);
    put(0, name.as_bytes());
    put(100, format!("{:07o}\0", 0o644).as_bytes());
    put(108, b"0000000\0");
    put(116, b"0000000\0");
    put(124, format!("{size:011o}\0").as_bytes());
    put(136, format!("{mtime:011o}\0").as_bytes());
    put(148, b"        ");
    put(156, b"0");
    put(257, b"ustar\0");
    put(263, b"00");
    put(265, b"root");
    put(297, b"root");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn the_bundle_unpacks_to_the_key_and_its_checksum() {
        let key: Vec<u8> = (0..64).collect();
        let gz = base64::engine::general_purpose::STANDARD
            .decode(encode(&key, 1_700_000_000))
            .unwrap();
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(&gz[..])
            .read_to_end(&mut tar)
            .unwrap();
        assert_eq!(tar.len() % BLOCK, 0);
        assert_eq!(&tar[0..11], b"./drone.key");
        assert_eq!(&tar[257..262], b"ustar");
        assert_eq!(&tar[BLOCK..BLOCK + 64], &key[..]);
        // The header checksum covers the header with its own field as spaces.
        let mut h = tar[..BLOCK].to_vec();
        let stored = u32::from_str_radix(std::str::from_utf8(&h[148..154]).unwrap(), 8).unwrap();
        h[148..156].copy_from_slice(b"        ");
        assert_eq!(stored, h.iter().map(|&b| u32::from(b)).sum::<u32>());
        let second = &tar[2 * BLOCK..3 * BLOCK];
        assert_eq!(&second[..14], b"./checksum.txt");
        let body = &tar[3 * BLOCK..3 * BLOCK + 52];
        let line = std::str::from_utf8(body).unwrap();
        assert!(line.ends_with("  drone.key\n"), "{line:?}");
        assert_eq!(line.len(), 40 + 2 + 9 + 1);
    }
}
