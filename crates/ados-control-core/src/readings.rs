//! Reading and rounding the host's hardware signals, shared by every status
//! route so one value has one wire form.

use serde_json::{Map, Value};

pub const BYTES_PER_MB: f64 = 1024.0 * 1024.0;
pub const BYTES_PER_GB: f64 = 1024.0 * 1024.0 * 1024.0;

/// A numeric signal value, or `None` if absent / non-numeric. A JSON `bool` is
/// not a `Number`, so it is excluded.
pub fn signal_num(signals: &Map<String, Value>, key: &str) -> Option<f64> {
    signals.get(key).and_then(Value::as_f64)
}

/// Memory used percentage from the total + available byte signals: `(total -
/// available) / total * 100`. `None` when either signal is absent; `0.0` when
/// total is non-positive.
pub fn memory_percent(signals: &Map<String, Value>) -> Option<f64> {
    let total = signal_num(signals, "mem.total_bytes")?;
    let avail = signal_num(signals, "mem.avail_bytes")?;
    if total <= 0.0 {
        return Some(0.0);
    }
    Some((total - avail).max(0.0) / total * 100.0)
}

/// Filesystem used percentage from the total + used byte signals: `used /
/// total * 100`. `None` when either signal is absent; `0.0` when total is
/// non-positive.
pub fn disk_percent(signals: &Map<String, Value>) -> Option<f64> {
    let total = signal_num(signals, "disk.fs_total_bytes")?;
    let used = signal_num(signals, "disk.fs_used_bytes")?;
    if total <= 0.0 {
        return Some(0.0);
    }
    Some(used / total * 100.0)
}

/// Round to one decimal place.
pub fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// Round to two decimal places.
pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Round to the nearest integer, ties to even: the rounding the MB
/// conversions use on the wire.
pub fn round_int(v: f64) -> i64 {
    v.round_ties_even() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rounding_matches_the_wire_values() {
        assert_eq!(
            (round1(12.34), round1(12.35), round1(0.0)),
            (12.3, 12.4, 0.0)
        );
        assert_eq!(
            (round2(0.425), round2(1.005), round2(0.42)),
            (0.43, 1.0, 0.42)
        );
        // Ties go to the even neighbour.
        assert_eq!([0.5, 1.5, 2.5, 2.4].map(round_int), [0, 2, 2, 2]);
    }

    #[test]
    fn a_non_numeric_signal_is_no_reading() {
        let s = json!({"n": 4, "b": true, "t": "4"});
        let s = s.as_object().unwrap();
        assert_eq!(signal_num(s, "n"), Some(4.0));
        for k in ["b", "t", "absent"] {
            assert_eq!(signal_num(s, k), None, "{k}");
        }
    }
}
