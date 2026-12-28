//! The two saved networks of a drone that joins a ground station's hotspot.
//!
//! The hotspot broadcasts one name from every radio. [`PROFILE`] joins whichever
//! radio answers; [`PINNED`] is the same network held to the one radio the
//! ground station assigned, at a higher priority. So a drone settles on its own
//! radio, and moves to another by itself when that one is gone.
//!
//! [`PROFILE`] is written as a NetworkManager keyfile rather than through
//! `nmcli`: the passphrase then never stands in a command line, and the network
//! is saved with the hotspot out of range. It names the Wi-Fi chip's driver and
//! no interface, because interface names move between boots and the flight radio
//! may be the one that gets this one.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};

use crate::cmd::{CmdOut, CmdRunner};

/// The saved network for any of the hotspot's radios.
pub const PROFILE: &str = "ados-fleet";

/// The saved network for the assigned radio.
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

    /// Save the hotspot's network for the Wi-Fi chip bound to `driver`, in
    /// range or not, and let NetworkManager use the radio. A network saved for
    /// another hotspot, its pinned twin included, is replaced.
    pub async fn save(&self, ssid: &str, psk: &str, driver: &str) -> Result<(), String> {
        let path = self.dir.join(format!("{PROFILE}.nmconnection"));
        let body = render(ssid, psk, driver);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
            // It would hold the previous hotspot's passphrase and radio.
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

    /// Forget the hotspot, its passphrase with it. The drone leaves it when it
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

    /// Move to the pinned radio now, and back to `back_to` when it does not
    /// take the drone. Whether the drone is on the pinned radio.
    pub async fn move_to_pinned(&self, back_to: Option<&str>) -> bool {
        let up = |network: &'static str| async move {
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
        };
        let moved = up(PINNED).await;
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
        if !up(back).await.ok() {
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
