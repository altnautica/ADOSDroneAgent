//! The armed interlock: whether an upgrade may restart the MAVLink, radio and
//! video services now.
//!
//! A drone judges its own flight controller, and no fresh `armed: false` state
//! fails closed. A ground station judges the drones it relays, plus a flight
//! controller of its own when it has one. A ground station with none is refused
//! only while it hears an armed drone: with no state to read there is no
//! vehicle on this node that could be armed, so an unattended upgrade runs.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ados_protocol::armed::judgement::VehicleArmed;
use serde_json::Value;

/// How long the one-shot vehicle-state read waits for a frame.
const STATE_READ_TIMEOUT: Duration = Duration::from_secs(2);

/// The router's vehicle-state socket, under the agent's run directory
/// (`ADOS_RUN_DIR`, default `/run/ados`), the same resolution the services use.
pub(super) fn state_socket_path() -> PathBuf {
    ados_protocol::paths::state_sock()
}

/// Whether a profile carries a vehicle link an upgrade would drop. A visor's
/// MAVLink peer is a handheld sensor hub, never an aircraft in flight.
pub fn profile_carries_vehicle(profile: &str) -> bool {
    matches!(profile, "drone" | "ground_station")
}

/// Whether this node looks like it has a flight controller of its own: the
/// config names one (a network address, or a serial device that is present), or
/// a USB serial device a flight controller could be is plugged in. Read only
/// when the router cannot say.
pub(super) fn local_flight_controller() -> bool {
    let config = std::fs::read_to_string(crate::env::CONFIG_YAML).unwrap_or_default();
    local_flight_controller_in(&config, Path::new("/dev"))
}

fn local_flight_controller_in(config: &str, dev: &Path) -> bool {
    let doc: serde_norway::Value = serde_norway::from_str(config).unwrap_or_default();
    let field = |key: &str| {
        doc.get("mavlink")
            .and_then(|m| m.get(key))
            .and_then(serde_norway::Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
    };
    // `source: auto` ignores a `serial_port` left over from an earlier choice.
    if !field("source").eq_ignore_ascii_case("auto") {
        let target = field("serial_port");
        let present = match target.strip_prefix("/dev/") {
            Some(node) => dev.join(node).exists(),
            None => !target.is_empty(),
        };
        if present {
            return true;
        }
    }
    std::fs::read_dir(dev).is_ok_and(|nodes| {
        nodes.flatten().any(|n| {
            let name = n.file_name();
            let name = name.to_string_lossy();
            name.starts_with("ttyACM") || name.starts_with("ttyUSB")
        })
    })
}

/// Read one vehicle-state snapshot from `state_socket`. Steps run synchronously
/// on the installer's `#[tokio::main]` thread, where a nested `block_on`
/// panics, so the read runs on a thread of its own with its own runtime. A
/// runtime that cannot be built, or a read thread that dies, reads as no
/// snapshot, like an absent socket.
fn read_snapshot(state_socket: &Path) -> Option<(Instant, Value)> {
    let path = state_socket.to_path_buf();
    std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(ados_protocol::armed::read_state_snapshot(
                &path,
                STATE_READ_TIMEOUT,
            ))
    })
    .join()
    .ok()
    .flatten()
}

fn vehicle_armed(
    state_socket: &Path,
    ground_station: bool,
    local_fc: impl FnOnce() -> bool,
) -> bool {
    let snapshot = read_snapshot(state_socket);
    if ground_station && snapshot.is_none() {
        return local_fc();
    }
    VehicleArmed::default().refuses(ground_station, snapshot)
}

/// The refusal for an upgrade while the vehicle is, or may be, armed, or
/// `None` when the run may proceed. Only an upgrade of a vehicle-carrying
/// profile is checked; `--force-armed` overrides. `local_fc` says whether a
/// ground station has a flight controller of its own, asked only when its
/// router gives no state.
pub fn armed_refusal(
    upgrading: bool,
    force_armed: bool,
    profile: &str,
    state_socket: &Path,
    local_fc: impl FnOnce() -> bool,
) -> Option<String> {
    if !upgrading || !profile_carries_vehicle(profile) {
        return None;
    }
    if !vehicle_armed(state_socket, profile == "ground_station", local_fc) {
        return None;
    }
    if force_armed {
        tracing::warn!("vehicle is armed or its arm state is unknown; proceeding (--force-armed)");
        return None;
    }
    Some(
        "refusing to upgrade: the vehicle is armed or its arm state is unknown \
         (the upgrade restarts the MAVLink, radio and video services). Disarm \
         and retry, or pass --force-armed to proceed anyway"
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_FC: fn() -> bool = || false;
    const FC: fn() -> bool = || true;

    #[test]
    fn an_unreadable_state_is_refused_where_a_flight_controller_may_be_armed() {
        let dir = tempfile::tempdir().unwrap();
        // No router state socket: the arm state is unknown.
        let sock = dir.path().join("state.sock");
        for (profile, fc) in [("drone", NO_FC), ("ground_station", FC)] {
            let why = armed_refusal(true, false, profile, &sock, fc).expect("refused");
            assert!(why.contains("armed"), "{why}");
            assert!(why.contains("--force-armed"), "{why}");
        }
        // A ground station with no flight controller has nothing to ask about.
        assert_eq!(
            armed_refusal(true, false, "ground_station", &sock, NO_FC),
            None
        );
        // A fresh install, and a profile with no vehicle link, are not checked.
        assert_eq!(armed_refusal(false, false, "drone", &sock, FC), None);
        for profile in ["workstation", "compute", "visor"] {
            assert_eq!(armed_refusal(true, false, profile, &sock, FC), None);
        }
    }

    #[test]
    fn a_local_flight_controller_is_found_by_config_or_by_usb() {
        let dir = tempfile::tempdir().unwrap();
        let dev = dir.path();
        let found = |config: &str| local_flight_controller_in(config, dev);
        assert!(!found(""));
        assert!(!found("mavlink:\n  source: auto\n  serial_port: \"\"\n"));
        // A configured port that is gone is no flight controller.
        let serial = "mavlink:\n  source: serial\n  serial_port: /dev/ttyAMA0\n";
        assert!(!found(serial));
        std::fs::write(dev.join("ttyAMA0"), "").unwrap();
        assert!(found(serial));
        // `auto` ignores the leftover port, and a bare UART says nothing.
        assert!(!found(
            "mavlink:\n  source: auto\n  serial_port: /dev/ttyAMA0\n"
        ));
        assert!(found("mavlink:\n  serial_port: udp:127.0.0.1:14550\n"));
        std::fs::write(dev.join("ttyACM0"), "").unwrap();
        assert!(found(""));
    }

    /// Answers each connection on `sock` with one `state` frame.
    #[cfg(unix)]
    fn serve_state(sock: &Path, state: Value) {
        let listener = std::os::unix::net::UnixListener::bind(sock).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let frame = ados_protocol::state::encode_v2(&state).unwrap();
                let _ = std::io::Write::write_all(&mut stream.unwrap(), &frame);
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_ground_station_is_judged_by_the_drone_it_relays_and_its_own_controller() {
        let dir = tempfile::tempdir().unwrap();
        let refused = |name: &str, state: Value| {
            let sock = dir.path().join(name);
            serve_state(&sock, state);
            armed_refusal(true, false, "ground_station", &sock, NO_FC).is_some()
        };
        let relaying = |armed: bool| {
            serde_json::json!({"armed": false, "relayed_vehicle": {
                "fresh": true,
                "vehicle": {"armed": armed, "last_heartbeat": "2026-11-20T00:00:00Z"},
            }})
        };
        assert!(refused("flying.sock", relaying(true)));
        assert!(!refused("landed.sock", relaying(false)));
        // A controller of its own counts only while it is connected.
        let own = |connected: bool| serde_json::json!({"armed": true, "fc_connected": connected});
        assert!(refused("own.sock", own(true)));
        assert!(!refused("gone.sock", own(false)));
    }

    #[test]
    fn force_armed_proceeds() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("state.sock");
        assert_eq!(armed_refusal(true, true, "drone", &sock, FC), None);
        assert_eq!(armed_refusal(true, true, "ground_station", &sock, FC), None);
    }

    /// The installer drives its steps from `#[tokio::main]`: the armed check
    /// must not nest a runtime (a nested `block_on` panicked every upgrade).
    #[tokio::test]
    async fn armed_check_runs_inside_a_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("state.sock");
        assert!(armed_refusal(true, false, "drone", &sock, NO_FC).is_some());
        assert_eq!(armed_refusal(true, true, "drone", &sock, NO_FC), None);
    }
}
