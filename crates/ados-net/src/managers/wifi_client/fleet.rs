//! The saved networks of a drone that joins a ground station's fleet, over the
//! ground station's own hotspot or the operator's router.
//!
//! The network broadcasts one name from every radio. [`PROFILE`] joins whichever
//! radio answers; [`PINNED`] is the same network held to the one radio of its
//! hotspot the ground station assigned, at a higher priority. So a drone settles
//! on its own radio, and moves to another by itself when that one is gone. A
//! drone on a router has [`PROFILE`] alone.
//!
//! [`PROFILE`] is written as a NetworkManager keyfile rather than through
//! `nmcli`: the passphrase then never stands in a command line, and the network
//! is saved with the network out of range. It names the Wi-Fi chip's driver and
//! no interface, because interface names move between boots and the flight radio
//! may be the one that gets this one.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};

use crate::cmd::{CmdOut, CmdRunner};

/// The saved network for any of its radios.
pub const PROFILE: &str = "ados-fleet";

/// The saved network for the assigned radio of a hotspot.
pub const PINNED: &str = "ados-fleet-pinned";

const PRIORITY: u8 = 10;
const PINNED_PRIORITY: &str = "20";

/// One id for good, so a new join file replaces the network instead of adding
/// a second one.
const PROFILE_UUID: &str = "e1a1acac-8a62-597f-8925-254d69e8ba01";

/// Where NetworkManager keeps its keyfiles.
const CONNECTIONS_DIR: &str = "/etc/NetworkManager/system-connections";

const NMCLI_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a radio has to take the drone, in seconds as `nmcli --wait` reads
/// it, and the deadline on the command around it.
const ASSOCIATE_WAIT_S: &str = "15";
const ASSOCIATE_TIMEOUT: Duration = Duration::from_secs(20);

/// The deadline on a scan. nmcli runs one when the last is older than 30 s, and
/// waits up to 15 s for it.
const SCAN_TIMEOUT: Duration = Duration::from_secs(20);

/// A saved Wi-Fi network in use.
struct ActiveWifi {
    uuid: String,
    /// Whether it is [`PROFILE`] or [`PINNED`].
    of_fleet: bool,
    /// Whether the drone is on it, not still connecting.
    connected: bool,
}

/// Whether `bssid` is one: six colon-separated hex pairs.
pub fn is_bssid(bssid: &str) -> bool {
    let mut pairs = 0;
    bssid.split(':').all(|pair| {
        pairs += 1;
        pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_hexdigit())
    }) && pairs == 6
}

/// The fleet's saved networks on this drone.
pub struct FleetNetwork {
    dir: PathBuf,
    runner: Arc<dyn CmdRunner>,
}

impl FleetNetwork {
    pub fn new(runner: Arc<dyn CmdRunner>) -> Self {
        Self::at(PathBuf::from(CONNECTIONS_DIR), runner)
    }

    /// With the keyfile directory at an explicit path.
    pub fn at(dir: PathBuf, runner: Arc<dyn CmdRunner>) -> Self {
        Self { dir, runner }
    }

    async fn nmcli(&self, args: &[&str]) -> CmdOut {
        let mut argv = vec!["nmcli"];
        argv.extend(args);
        self.runner.run(&argv, NMCLI_TIMEOUT).await
    }

    /// Save the fleet's network for the Wi-Fi chip bound to `driver`, in
    /// range or not, and let NetworkManager use the radio. A network saved for
    /// another fleet, its pinned twin included, is replaced.
    pub async fn save(&self, ssid: &str, psk: &str, driver: &str) -> Result<(), String> {
        let path = self.dir.join(format!("{PROFILE}.nmconnection"));
        let body = render(ssid, psk, driver);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
            // It would hold the previous network's passphrase and radio.
            self.forget_pinned().await;
            ados_protocol::sidecar::write_atomic(&path, body.as_bytes(), 0o600)
                .map_err(|e| format!("the Wi-Fi network cannot be saved: {e}"))?;
        }
        let file = path.to_string_lossy();
        ok(self.nmcli(&["connection", "load", file.as_ref()]).await)?;
        // An image ships with the Wi-Fi switched off until a country is chosen.
        ok(self.nmcli(&["radio", "wifi", "on"]).await)
    }

    /// Hold the drone to no radio any more.
    pub async fn forget_pinned(&self) {
        self.forget(PINNED).await;
    }

    /// Forget the network, its passphrase with it. The drone leaves it when it
    /// is on it now.
    pub async fn forget_all(&self) {
        self.forget(PINNED).await;
        self.forget(PROFILE).await;
    }

    /// Delete `profile`. The keyfile goes as well, since NetworkManager may not
    /// be up yet to delete it.
    async fn forget(&self, profile: &str) {
        self.nmcli(&["connection", "delete", "id", profile]).await;
        let path = self.dir.join(format!("{profile}.nmconnection"));
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                warn!(path = %path.display(), error = %e, "fleet_wifi_forget_failed");
            }
            _ => {}
        }
    }

    /// The radio the drone is held to; `None` when it is held to none.
    pub async fn pinned_bssid(&self) -> Option<String> {
        let out = self
            .nmcli(&[
                "-g",
                "802-11-wireless.bssid",
                "connection",
                "show",
                "id",
                PINNED,
            ])
            .await;
        // Terse output escapes the colons.
        let bssid = out.stdout.trim().replace('\\', "");
        (out.ok() && is_bssid(&bssid)).then_some(bssid)
    }

    /// The radio the drone is on now, whichever network put it there.
    pub async fn current_bssid(&self) -> Option<String> {
        let out = self
            .nmcli(&[
                "-t",
                "-f",
                "ACTIVE,BSSID",
                "device",
                "wifi",
                "list",
                "--rescan",
                "no",
            ])
            .await;
        crate::nmcli::parse_terse(&out.stdout, 2)
            .into_iter()
            .find(|row| row[0].trim() == "yes")
            .map(|row| row[1].trim().to_string())
    }

    /// Hold the drone to `bssid` from its next connection on.
    pub async fn pin(&self, bssid: &str) -> Result<(), String> {
        let known = self.nmcli(&["connection", "show", "id", PINNED]).await.ok();
        if !known {
            ok(self
                .nmcli(&["connection", "clone", "id", PROFILE, PINNED])
                .await)?;
        }
        ok(self
            .nmcli(&[
                "connection",
                "modify",
                "id",
                PINNED,
                "802-11-wireless.bssid",
                bssid,
                "connection.autoconnect-priority",
                PINNED_PRIORITY,
            ])
            .await)
    }

    /// Whether a scan finds a radio with the name `ssid`.
    pub async fn in_range(&self, ssid: &str) -> bool {
        // In hex, because the plain form rewrites what is not text.
        let wanted: String = ssid.bytes().map(|b| format!("{b:02X}")).collect();
        let argv = ["nmcli", "-g", "SSID-HEX", "device", "wifi", "list"];
        let out = self.runner.run(&argv, SCAN_TIMEOUT).await;
        out.stdout
            .lines()
            .any(|name| name.trim().eq_ignore_ascii_case(&wanted))
    }

    /// Leave the Wi-Fi the drone is on for [`PROFILE`], and go back to it when
    /// the network does not take the drone.
    ///
    /// Only for a network that is [`Self::in_range`]: NetworkManager takes an
    /// asked-for network it cannot see for a hidden one, and drops the present
    /// Wi-Fi to look for it.
    pub async fn activate(&self) -> Result<(), String> {
        let before = self.other_wifi().await;
        let moved = ok(self.up(PROFILE).await);
        if let (Err(_), Some(uuid)) = (&moved, before) {
            // By itself NetworkManager would try the fleet's network again and
            // again, which has the higher priority.
            let back = ["--wait", "0", "connection", "up", "uuid", &uuid];
            if !self.nmcli(&back).await.ok() {
                warn!("fleet_wifi_return_failed");
            }
        }
        moved
    }

    /// Whether the drone's Wi-Fi is on the fleet's network, by whichever of its
    /// two saved networks.
    pub async fn is_active(&self) -> bool {
        let active = self.active_wifi().await;
        active.iter().any(|wifi| wifi.of_fleet && wifi.connected)
    }

    /// The id of the saved Wi-Fi network the drone is on, when that is not the
    /// fleet's.
    async fn other_wifi(&self) -> Option<String> {
        let active = self.active_wifi().await;
        let other = active.into_iter().find(|wifi| !wifi.of_fleet);
        other.map(|wifi| wifi.uuid)
    }

    async fn active_wifi(&self) -> Vec<ActiveWifi> {
        let fields = "NAME,UUID,TYPE,STATE";
        let out = self
            .nmcli(&["-t", "-f", fields, "connection", "show", "--active"])
            .await;
        crate::nmcli::parse_terse(&out.stdout, 4)
            .into_iter()
            .filter(|row| row[2] == "802-11-wireless")
            .map(|mut row| ActiveWifi {
                of_fleet: row[0] == PROFILE || row[0] == PINNED,
                connected: row[3] == "activated",
                uuid: row.swap_remove(1),
            })
            .collect()
    }

    /// Bring the saved `network` up and wait for it.
    async fn up(&self, network: &str) -> CmdOut {
        let argv = [
            "nmcli",
            "--wait",
            ASSOCIATE_WAIT_S,
            "connection",
            "up",
            "id",
            network,
        ];
        self.runner.run(&argv, ASSOCIATE_TIMEOUT).await
    }

    /// Move to the pinned radio now, and back to `back_to` when it does not
    /// take the drone. Whether the drone is on the pinned radio.
    pub async fn move_to_pinned(&self, back_to: Option<&str>) -> bool {
        let moved = self.up(PINNED).await;
        if moved.ok() {
            info!("fleet_wifi_moved");
            return true;
        }
        warn!(error = %reason(&moved), ?back_to, "fleet_wifi_move_failed_going_back");
        let back = match back_to {
            Some(bssid) => match self.pin(bssid).await {
                Ok(()) => PINNED,
                Err(_) => PROFILE,
            },
            None => PROFILE,
        };
        // When this fails too, NetworkManager keeps trying both by itself.
        if !self.up(back).await.ok() {
            warn!("fleet_wifi_return_failed");
        }
        false
    }
}

fn reason(out: &CmdOut) -> String {
    let said = out.stderr.trim();
    if said.is_empty() {
        format!("nmcli exited {}", out.rc)
    } else {
        said.to_string()
    }
}

fn ok(out: CmdOut) -> Result<(), String> {
    if out.ok() {
        Ok(())
    } else {
        Err(reason(&out))
    }
}

/// The keyfile for [`PROFILE`]. `autoconnect-retries=0` retries for good, where
/// the default gives up after four tries.
fn render(ssid: &str, psk: &str, driver: &str) -> String {
    // Bytes, because a keyfile string cannot carry every name a radio can.
    let ssid: String = ssid.bytes().map(|b| format!("{b};")).collect();
    // The keyfile format eats a leading space and reads a backslash as an escape.
    let psk = psk.replace('\\', "\\\\").replace(' ', "\\s");
    format!(
        "[connection]\n\
         id={PROFILE}\n\
         uuid={PROFILE_UUID}\n\
         type=wifi\n\
         autoconnect-priority={PRIORITY}\n\
         autoconnect-retries=0\n\
         \n\
         [match]\n\
         driver={driver};\n\
         \n\
         [wifi]\n\
         mode=infrastructure\n\
         powersave=2\n\
         ssid={ssid}\n\
         \n\
         [wifi-security]\n\
         key-mgmt=wpa-psk\n\
         psk={psk}\n\
         \n\
         [ipv4]\n\
         method=auto\n\
         \n\
         [ipv6]\n\
         method=auto\n"
    )
}

#[cfg(test)]
#[path = "fleet_tests.rs"]
mod tests;
