//! MAVLink frame checks, key parsing and SETUP_SIGNING frame building.

use ados_protocol::mavlink::{is_signed, sys_comp};
use ados_protocol::mavlink_signing::signed_with;

use super::*;

/// The autopilot's component id, which a zero ("every component") target means
/// when it is the FC's own frames that are watched.
const COMP_AUTOPILOT1: u8 = 1;

/// A key from a request body: zeroed on drop, and never printed.
pub(super) struct EnrollKey(Key);

impl std::ops::Deref for EnrollKey {
    type Target = Key;
    fn deref(&self) -> &Key {
        &self.0
    }
}

impl Drop for EnrollKey {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

impl std::fmt::Debug for EnrollKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EnrollKey(..)")
    }
}

/// Whether `frame` comes from `system` and is signed with `key`.
pub(super) fn signed_by(frame: &[u8], system: u8, key: &Key) -> bool {
    sys_comp(frame).is_some_and(|(s, _)| s == system) && signed_with(frame, key)
}

/// Whether `frame` is an unsigned one from the FC at `system`/`component`: a
/// MAVLink 2 frame with the signed flag clear, or any MAVLink 1 frame (v1 has
/// no signing). Another component of the vehicle never signs, so its frames say
/// nothing about the FC.
pub(super) fn unsigned_from(frame: &[u8], system: u8, component: u8) -> bool {
    let component = if component == 0 {
        COMP_AUTOPILOT1
    } else {
        component
    };
    !is_signed(frame) && sys_comp(frame) == Some((system, component))
}

/// The disable target: the body's system/component (bounded like enrolment),
/// each falling back to the resolved FC target `fc` when omitted.
pub(super) fn disable_target(
    body: Option<DisableRequest>,
    fc: (u8, u8),
) -> Result<(u8, u8), &'static str> {
    let Some(b) = body else {
        return Ok(fc);
    };
    let system = bounded_u8(b.target_system.unwrap_or(i64::from(fc.0)), 1, 255)
        .map_err(|()| "target_system out of range")?;
    let component = bounded_u8(b.target_component.unwrap_or(i64::from(fc.1)), 0, 255)
        .map_err(|()| "target_component out of range")?;
    Ok((system, component))
}

/// Parse a 64-char lowercase-hex string into a 32-byte key, with the fixed
/// error messages the 400 body carries:
/// a non-64-length input is `key_hex must be 64 hex chars, got <n>`; a non-hex
/// input is `key_hex is not valid hex: <reason>`.
pub(super) fn parse_key_hex(key_hex: &str) -> Result<EnrollKey, String> {
    if key_hex.len() != 64 {
        return Err(format!(
            "key_hex must be 64 hex chars, got {}",
            key_hex.len()
        ));
    }
    let mut bytes =
        decode_hex(key_hex).map_err(|reason| format!("key_hex is not valid hex: {reason}"))?;
    let mut key = EnrollKey([0; KEY_LEN]);
    key.0.copy_from_slice(&bytes);
    bytes.fill(0);
    Ok(key)
}

/// Decode a hex string (even length, only `0-9a-fA-F`) into bytes. Returns a
/// short reason string on a bad char or an odd length, used to build the
/// `key_hex is not valid hex:` message. (The length is already checked to 64 by
/// the caller, so the odd-length arm is defensive.)
pub(super) fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("odd-length string".to_string());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_nibble(bytes[i])?;
        let lo = hex_nibble(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Ok(out)
}

/// One hex nibble (0-15) for an ASCII hex digit, or a reason string for a
/// non-hex byte.
pub(super) fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        other => Err(format!("Non-hexadecimal digit found: '{}'", other as char)),
    }
}

/// Coerce a JSON-parsed integer into a `u8` within `[lo, hi]`, returning `Err`
/// when out of range (the body's field bounds). An in-range value is the byte;
/// anything outside is a 400 at the
/// call site.
pub(super) fn bounded_u8(value: i64, lo: i64, hi: i64) -> Result<u8, ()> {
    if (lo..=hi).contains(&value) {
        Ok(value as u8)
    } else {
        Err(())
    }
}

/// The first 8 hex chars of sha256 over the key — a fingerprint safe to display
/// and log.
pub(super) fn fingerprint(key: &[u8]) -> String {
    let digest = Sha256::digest(key);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex[..8].to_string()
}

/// Seconds since 2015-01-01 UTC, in 10-microsecond units.
pub(super) fn initial_timestamp_10us(now: OffsetDateTime) -> u64 {
    let seconds_since_2015 = now.unix_timestamp() as f64 + now.nanosecond() as f64 / 1e9
        - EPOCH_2015_UNIX_SECONDS as f64;
    let scaled = (seconds_since_2015 * TEN_US_PER_SECOND) as i64;
    scaled.max(0) as u64
}

/// Build a `SETUP_SIGNING` v2 frame with the signing source identity. The key is
/// copied into the 32-byte field (callers pass exactly 32 bytes). Returns `Err`
/// only on a serialize failure, which the route maps to a 500.
pub(super) fn build_setup_signing_frame(
    target_system: u8,
    target_component: u8,
    key: &[u8],
    initial_timestamp: u64,
) -> Result<Vec<u8>, ()> {
    let mut secret_key = [0u8; KEY_LEN];
    let n = key.len().min(KEY_LEN);
    secret_key[..n].copy_from_slice(&key[..n]);
    let msg = MavMessage::SETUP_SIGNING(SETUP_SIGNING_DATA {
        target_system,
        target_component,
        secret_key,
        initial_timestamp,
    });
    serialize_signing(&msg)
}

/// Serialize a message into a complete v2 frame with the signing source identity.
pub(super) fn serialize_signing(msg: &MavMessage) -> Result<Vec<u8>, ()> {
    let header = MavHeader {
        system_id: SOURCE_SYSTEM_ID,
        component_id: SOURCE_COMPONENT_ID,
        // The router stamps its own sequence on its frames; a client-written
        // signing frame carries 0 (ArduPilot routes SETUP_SIGNING by target
        // regardless of the sequence).
        sequence: 0,
    };
    mavlink::serialize_v2(header, msg).map_err(|e| {
        tracing::error!(error = %e, "signing frame serialize failed");
    })
}

/// Render a UTC `OffsetDateTime` as `YYYY-MM-DDTHH:MM:SS+00:00`: a zero-padded
/// date + time at seconds precision and the explicit
/// `+00:00` UTC offset (the numeric offset, never `Z`). Built from the
/// date/time fields directly so no format-description machinery is needed.
pub(super) fn iso8601_seconds_utc(dt: OffsetDateTime) -> String {
    let date = dt.date();
    let time = dt.time();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        date.year(),
        u8::from(date.month()),
        date.day(),
        time.hour(),
        time.minute(),
        time.second(),
    )
}
