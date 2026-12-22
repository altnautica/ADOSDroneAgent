//! zbus-backed ModemManager1 client. Pure-Rust D-Bus (no dbus-sys / libdbus,
//! no ring); reuses the tokio runtime via zbus's `tokio` feature.

use super::*;
use std::collections::HashMap;

use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value as ZValue};
use zbus::{Connection, Proxy};

/// `MM_BEARER_IP_METHOD_STATIC`: the host must apply the address itself.
const IP_METHOD_STATIC: u32 = 2;

/// The static IPv4 settings out of a bearer's `Ip4Config` dict, or `None`
/// when the method is not static or the address is missing.
fn parse_ip4_static(cfg: &HashMap<String, OwnedValue>) -> Option<Ip4Static> {
    let method = cfg.get("method").and_then(|v| u32::try_from(v).ok())?;
    if method != IP_METHOD_STATIC {
        return None;
    }
    let address = cfg
        .get("address")
        .and_then(|v| <&str>::try_from(v).ok())
        .filter(|a| !a.is_empty())?
        .to_string();
    let prefix = cfg
        .get("prefix")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(32);
    let gateway = cfg
        .get("gateway")
        .and_then(|v| <&str>::try_from(v).ok())
        .filter(|g| !g.is_empty())
        .map(str::to_string);
    Some(Ip4Static {
        address,
        prefix,
        gateway,
    })
}

/// The ObjectManager `GetManagedObjects` reply shape (`a{oa{sa{sv}}}`); we
/// only need the object-path keys.
type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

/// `MM_MODEM_STATE_ENABLED`: the radio is on from this state up.
const MM_STATE_ENABLED: i32 = 6;

/// The name of an `MMModemState`; `None` for unknown.
fn state_name(state: i32) -> Option<&'static str> {
    Some(match state {
        -1 => "failed",
        1 => "initializing",
        2 => "locked",
        3 => "disabled",
        4 => "disabling",
        5 => "enabling",
        6 => "enabled",
        7 => "searching",
        8 => "registered",
        9 => "disconnecting",
        10 => "connecting",
        11 => MODEM_STATE_CONNECTED,
        _ => return None,
    })
}

/// The fastest technology in an `MMModemAccessTechnology` bitmask; `None` when
/// the modem reports none.
fn access_technology(mask: u32) -> Option<&'static str> {
    const FASTEST_FIRST: &[(u32, &str)] = &[
        (1 << 15, "5g"),
        (1 << 14, "lte"),
        (1 << 16, "lte-m"),
        (1 << 17, "nb-iot"),
        (1 << 9, "hspa+"),
        (1 << 8, "hspa"),
        (1 << 7, "hsupa"),
        (1 << 6, "hsdpa"),
        (1 << 5, "umts"),
        (0b111 << 11, "evdo"),
        (1 << 10, "1xrtt"),
        (1 << 4, "edge"),
        (1 << 3, "gprs"),
        (0b11 << 1, "gsm"),
    ];
    FASTEST_FIRST
        .iter()
        .find(|(bits, _)| mask & bits != 0)
        .map(|(_, name)| *name)
}

/// One property read within the D-Bus deadline; `None` when it is absent or
/// the bus did not answer.
async fn property<T>(proxy: &Proxy<'_>, name: &str) -> Option<T>
where
    T: TryFrom<OwnedValue>,
    T::Error: Into<zbus::Error>,
{
    tokio::time::timeout(DBUS_TIMEOUT, proxy.get_property::<T>(name))
        .await
        .ok()?
        .ok()
}

pub struct ZbusModem;

impl ZbusModem {
    pub fn new() -> Self {
        Self
    }

    async fn connect(&self) -> Result<Connection, String> {
        tokio::time::timeout(DBUS_TIMEOUT, Connection::system())
            .await
            .map_err(|_| "dbus_connect_timeout".to_string())?
            .map_err(|e| e.to_string())
    }

    async fn bearer_proxy<'a>(
        &self,
        conn: &'a Connection,
        bearer: &OwnedObjectPath,
    ) -> Result<Proxy<'a>, String> {
        Proxy::new(
            conn,
            MM_SERVICE,
            bearer.as_str().to_string(),
            "org.freedesktop.ModemManager1.Bearer",
        )
        .await
        .map_err(|e| e.to_string())
    }

    /// First `/Modem/N` object path (skipping `/Bearer/` children).
    async fn first_modem_path(&self, conn: &Connection) -> Result<String, String> {
        let om = Proxy::new(
            conn,
            MM_SERVICE,
            MM_ROOT_PATH,
            "org.freedesktop.DBus.ObjectManager",
        )
        .await
        .map_err(|e| e.to_string())?;

        let managed: ManagedObjects =
            tokio::time::timeout(DBUS_TIMEOUT, om.call("GetManagedObjects", &()))
                .await
                .map_err(|_| "dbus_list_timeout".to_string())?
                .map_err(|e| e.to_string())?;

        let mut paths: Vec<String> = managed
            .keys()
            .map(|p| p.as_str().to_string())
            .filter(|p| p.contains("/ModemManager1/Modem/") && !p.contains("/Bearer/"))
            .collect();
        paths.sort();
        paths
            .into_iter()
            .next()
            .ok_or_else(|| "no_modem".to_string())
    }
}

#[async_trait]
impl ModemDbus for ZbusModem {
    async fn bring_up(&self, apn: &str) -> Result<DbusConnectResult, String> {
        let conn = self.connect().await?;
        let path = self.first_modem_path(&conn).await?;

        // Enable is best-effort (some modems auto-enable); a failure here is
        // logged but not fatal, matching the Python `enable_skipped` path.
        if let Ok(modem) = Proxy::new(
            &conn,
            MM_SERVICE,
            path.clone(),
            "org.freedesktop.ModemManager1.Modem",
        )
        .await
        {
            let _ =
                tokio::time::timeout(DBUS_TIMEOUT, modem.call::<_, _, ()>("Enable", &true)).await;
        }

        let simple = Proxy::new(
            &conn,
            MM_SERVICE,
            path,
            "org.freedesktop.ModemManager1.Modem.Simple",
        )
        .await
        .map_err(|e| e.to_string())?;

        let mut props: HashMap<&str, ZValue> = HashMap::new();
        props.insert("apn", ZValue::from(apn));
        // Connect returns the new bearer's object path: kept so the
        // manager can read the bearer's interface, IPv4 settings and
        // connection state.
        let bearer: OwnedObjectPath =
            tokio::time::timeout(CONNECT_TIMEOUT, simple.call("Connect", &props))
                .await
                .map_err(|_| "dbus_connect_timeout".to_string())?
                .map_err(|e| e.to_string())?;

        let proxy = self.bearer_proxy(&conn, &bearer).await?;
        let iface = property::<String>(&proxy, "Interface")
            .await
            .unwrap_or_default();
        let ip4 = property::<HashMap<String, OwnedValue>>(&proxy, "Ip4Config").await;
        let ip4_static = ip4.as_ref().and_then(parse_ip4_static);
        Ok(DbusConnectResult {
            iface,
            ip: ip4_static
                .as_ref()
                .map(|c| c.address.clone())
                .unwrap_or_default(),
            apn: apn.to_string(),
            bearer: bearer.as_str().to_string(),
            ip4_static,
        })
    }

    async fn bearer_connected(&self, bearer: &str) -> Result<bool, String> {
        let conn = self.connect().await?;
        let path = OwnedObjectPath::try_from(bearer).map_err(|e| e.to_string())?;
        let proxy = self.bearer_proxy(&conn, &path).await?;
        tokio::time::timeout(DBUS_TIMEOUT, proxy.get_property::<bool>("Connected"))
            .await
            .map_err(|_| "dbus_bearer_timeout".to_string())?
            .map_err(|e| e.to_string())
    }

    async fn bring_down(&self) -> Result<(), String> {
        let conn = self.connect().await?;
        let path = self.first_modem_path(&conn).await?;
        let simple = Proxy::new(
            &conn,
            MM_SERVICE,
            path,
            "org.freedesktop.ModemManager1.Modem.Simple",
        )
        .await
        .map_err(|e| e.to_string())?;
        // Disconnect("/") tears down all bearers.
        let bearer = OwnedObjectPath::try_from("/").map_err(|e| e.to_string())?;
        tokio::time::timeout(
            DBUS_TIMEOUT * 2,
            simple.call::<_, _, ()>("Disconnect", &bearer),
        )
        .await
        .map_err(|_| "dbus_disconnect_timeout".to_string())?
        .map_err(|e| e.to_string())
    }

    async fn radio(&self) -> Result<Option<ModemRadio>, String> {
        let conn = self.connect().await?;
        let path = match self.first_modem_path(&conn).await {
            Ok(p) => p,
            Err(e) if e == "no_modem" => return Ok(None),
            Err(e) => return Err(e),
        };
        let modem = Proxy::new(
            &conn,
            MM_SERVICE,
            path.clone(),
            "org.freedesktop.ModemManager1.Modem",
        )
        .await
        .map_err(|e| e.to_string())?;
        let state = property::<i32>(&modem, "State").await;
        // ModemManager holds the quality at 0 while the radio is off, which is
        // not a reading of 0 %.
        let radio_on = state.is_some_and(|s| s >= MM_STATE_ENABLED);
        let signal_quality = property::<(u32, bool)>(&modem, "SignalQuality")
            .await
            .filter(|_| radio_on)
            .map(|(percent, _recent)| percent.min(100) as u8);
        let technology = property::<u32>(&modem, "AccessTechnologies")
            .await
            .and_then(access_technology)
            .map(str::to_string);
        let modem3gpp = Proxy::new(
            &conn,
            MM_SERVICE,
            path,
            "org.freedesktop.ModemManager1.Modem.Modem3gpp",
        )
        .await
        .map_err(|e| e.to_string())?;
        let operator = property::<String>(&modem3gpp, "OperatorName")
            .await
            .filter(|name| !name.is_empty());
        Ok(Some(ModemRadio {
            state: state.and_then(state_name).map(str::to_string),
            signal_quality,
            technology,
            operator,
        }))
    }

    async fn imsi(&self) -> Result<Option<String>, String> {
        let conn = self.connect().await?;
        let path = match self.first_modem_path(&conn).await {
            Ok(p) => p,
            Err(e) if e == "no_modem" => return Ok(None),
            Err(e) => return Err(e),
        };
        // The SIM IMSI lives on the 3GPP interface's `Imsi` property.
        let modem3gpp = Proxy::new(
            &conn,
            MM_SERVICE,
            path,
            "org.freedesktop.ModemManager1.Modem.Modem3gpp",
        )
        .await
        .map_err(|e| e.to_string())?;
        match tokio::time::timeout(DBUS_TIMEOUT, modem3gpp.get_property::<String>("Imsi")).await {
            Ok(Ok(imsi)) if !imsi.is_empty() => Ok(Some(imsi)),
            // Property absent / empty (no SIM) → no IMSI, not an error.
            Ok(_) => Ok(None),
            Err(_) => Err("dbus_imsi_timeout".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fastest_reported_technology_is_named() {
        // An LTE anchor with 5G reports both bits.
        assert_eq!(access_technology((1 << 14) | (1 << 15)), Some("5g"));
        assert_eq!(access_technology((1 << 5) | (1 << 6)), Some("hsdpa"));
        assert_eq!(access_technology(0), None);
    }

    #[test]
    fn an_unknown_modem_state_is_unreported() {
        assert_eq!(state_name(11), Some("connected"));
        assert_eq!(state_name(-1), Some("failed"));
        assert_eq!(state_name(0), None);
    }
}
