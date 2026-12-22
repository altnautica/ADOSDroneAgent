//! What the node's codes and the lane's frames mean on the mesh: region and
//! modem presets, known hardware, and the packet a lane frame becomes.

use std::io;

use crate::frame::{Beacon, Frame, Kind};
use ados_lora::airtime::Modem;

use super::msg::{self, port, LoraSettings, Position};

/// The firmware's preamble length (`RadioInterface.h`, `preambleLength`).
const PREAMBLE: u16 = 16;

/// The board name of a mesh.proto `HardwareModel` known to carry an SX1262
/// covering 863..928 MHz.
pub(super) fn known_board(hw_model: u32) -> Option<&'static str> {
    SX1262_863_928
        .iter()
        .find(|(code, _)| *code == hw_model)
        .map(|(_, name)| *name)
}

/// Bytes on the air for a lane frame, or `None` when the bridge does not
/// forward it.
pub(super) fn on_air_len(frame_bytes: &[u8]) -> io::Result<Option<usize>> {
    Ok(mesh_payload(frame_bytes)?.map(|(portnum, payload)| {
        MESH_HEADER_LEN + msg::data(portnum, &payload).len() + MESH_FIRMWARE_RESERVE
    }))
}

/// mesh.proto `HardwareModel` values of SX1262 boards covering 863..928 MHz.
const SX1262_863_928: &[(u32, &str)] = &[
    (7, "T_ECHO"),
    (9, "RAK4631"),
    (43, "HELTEC_V3"),
    (44, "HELTEC_WSL_V3"),
    (48, "HELTEC_WIRELESS_TRACKER"),
    (49, "HELTEC_WIRELESS_PAPER"),
    (58, "HELTEC_WIRELESS_TRACKER_V1_0"),
    (110, "HELTEC_V4"),
];

/// Plan preset names to config.proto `Config.LoRaConfig.RegionCode`.
const REGIONS: &[(&str, u32)] = &[
    ("US", 1),
    ("EU_433", 2),
    ("EU_868", 3),
    ("JP", 5),
    ("ANZ", 6),
    ("KR", 7),
    ("TW", 8),
    ("RU", 9),
    ("IN", 10),
    ("TH", 12),
    ("MY_919", 17),
    ("ANZ_433", 22),
    ("BR_902", 26),
];

/// The RegionCode for a plan's Meshtastic preset name.
pub fn region_code(name: &str) -> Option<u32> {
    REGIONS.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// SF, bandwidth (kHz) and coding-rate denominator of a config.proto
/// `ModemPreset`, from the firmware's `modemPresetToParams`
/// (`src/mesh/MeshRadio.h`, non-wide LoRa). Presets that function does not
/// list fall to its default, LONG_FAST.
fn preset_params(preset: u32) -> (u8, f64, u8) {
    match preset {
        8 => (7, 500.0, 5),  // SHORT_TURBO
        6 => (7, 250.0, 5),  // SHORT_FAST
        5 => (8, 250.0, 5),  // SHORT_SLOW
        4 => (9, 250.0, 5),  // MEDIUM_FAST
        3 => (10, 250.0, 5), // MEDIUM_SLOW
        9 => (11, 500.0, 8), // LONG_TURBO
        7 => (11, 125.0, 8), // LONG_MODERATE
        1 => (12, 125.0, 8), // LONG_SLOW
        _ => (11, 250.0, 5), // LONG_FAST
    }
}

/// `bwCodeToKHz` (`src/mesh/MeshRadio.h`): the bandwidth field's codes for
/// the fractional bandwidths.
fn bw_code_khz(code: u32) -> f64 {
    match code {
        31 => 31.25,
        62 => 62.5,
        200 => 203.125,
        400 => 406.25,
        800 => 812.5,
        1600 => 1625.0,
        c => f64::from(c),
    }
}

/// The modem a LoRa config runs, as the firmware derives it
/// (`RadioInterface::applyModemConfig`): the preset's parameters, a custom
/// coding rate 5..=8 overriding the preset's, or the explicit fields.
pub(super) fn modem_of(s: &LoraSettings) -> Modem {
    let (sf, bw, cr) = if s.use_preset {
        let (sf, bw, cr) = preset_params(s.modem_preset);
        let cr = match s.coding_rate {
            c @ 5..=8 => c as u8,
            _ => cr,
        };
        (sf, bw, cr)
    } else {
        (
            s.spread_factor.clamp(5, 12) as u8,
            bw_code_khz(s.bandwidth),
            s.coding_rate.clamp(5, 8) as u8,
        )
    };
    Modem {
        sf,
        // Rounded down: a narrower bandwidth only lengthens the charged airtime.
        bw_khz: (bw.floor() as u32).max(1),
        cr: cr - 4,
        preamble: PREAMBLE,
        crc: true,
        implicit_header: false,
    }
}

/// The unencrypted packet header the node puts in front of every packet on
/// the air (to, from, id, flags, channel hash, next hop, relay node).
const MESH_HEADER_LEN: usize = 16;
/// Fields the node firmware may add to a client packet before transmitting
/// it (`Data.bitfield`, `Position.time`), charged so the ledger never
/// undercounts. The `Data` body is encrypted with AES-CTR, which keeps its
/// length.
const MESH_FIRMWARE_RESERVE: usize = 8;

/// The `(portnum, payload)` a lane frame becomes on the mesh, or `None` for a
/// frame the bridge does not forward (status frames, beacons without a fix).
pub(super) fn mesh_payload(frame_bytes: &[u8]) -> io::Result<Option<(u32, Vec<u8>)>> {
    let (f, _) = Frame::decode(frame_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("lane frame: {e}")))?;
    Ok(match f.kind {
        Kind::Beacon => {
            let b = Beacon::from_payload(&f.payload)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("beacon: {e}")))?;
            b.position.map(|(lat, lon)| {
                let pos = Position {
                    latitude_i: Some((lat * 1e7).round() as i32),
                    longitude_i: Some((lon * 1e7).round() as i32),
                    altitude: b.alt_m.map(|a| a.round() as i32),
                };
                (port::POSITION_APP, pos.encode())
            })
        }
        Kind::Text => Some((port::TEXT_MESSAGE_APP, f.payload)),
        Kind::Status => None,
    })
}
