//! Peripheral manifests: the YAML files under `<etc>/peripherals/` that say
//! how to spot a device on a transport and what it exposes.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// How to spot the device. An empty match matches nothing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeripheralMatch {
    /// Hex USB ids, with or without `0x`.
    #[serde(default)]
    pub vid: Option<String>,
    #[serde(default)]
    pub pid: Option<String>,
    /// A device path under `/dev`, matched whole.
    #[serde(default)]
    pub regex: Option<String>,
    /// Narrows a `regex` match to the device's identity: attribute paths
    /// relative to `/sys/class/<class>/<node>`, each with the regex its whole
    /// value must match. A symlink (`device/driver`) compares by the name of
    /// its target.
    #[serde(default)]
    pub sysfs: BTreeMap<String, String>,
}

/// An action the peripheral exposes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeripheralAction {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub requires_confirm: bool,
    #[serde(default)]
    pub body_schema: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum PeripheralTransport {
    Usb,
    Serial,
    Network,
    Ble,
}

/// One peripheral type. `id` is what the routes address it by.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PeripheralManifest {
    pub id: String,
    pub display_name: String,
    pub transport: PeripheralTransport,
    #[serde(default, rename = "match")]
    pub matches: PeripheralMatch,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub actions: Vec<PeripheralAction>,
    #[serde(default)]
    pub config_schema: Option<Map<String, Value>>,
    #[serde(default)]
    pub status_endpoint: Option<String>,
    #[serde(default)]
    pub extra: Map<String, Value>,
}

impl PeripheralManifest {
    /// The addresses `extra.i2c_addr_candidates` names, as numbers or as
    /// `0x` text.
    pub fn i2c_addresses(&self) -> Vec<u16> {
        let Some(list) = self
            .extra
            .get("i2c_addr_candidates")
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };
        list.iter()
            .filter_map(|raw| match raw {
                Value::String(s) => match s.trim().strip_prefix("0x") {
                    Some(hex) => u16::from_str_radix(hex, 16).ok(),
                    None => s.trim().parse().ok(),
                },
                other => other.as_u64().and_then(|n| u16::try_from(n).ok()),
            })
            .collect()
    }
}

/// Every manifest in `dir`, in file order. A file that does not parse is
/// logged and skipped; the last of two files naming one id wins, in the first
/// one's place.
pub fn load(dir: &Path) -> Vec<PeripheralManifest> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    files.sort();
    let mut out: Vec<PeripheralManifest> = Vec::new();
    for path in files {
        let parsed = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| serde_norway::from_str(&text).map_err(|e| e.to_string()));
        let manifest: PeripheralManifest = match parsed {
            Ok(m) => m,
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "peripheral manifest skipped");
                continue;
            }
        };
        match out.iter_mut().find(|m| m.id == manifest.id) {
            Some(seen) => *seen = manifest,
            None => out.push(manifest),
        }
    }
    tracing::info!(count = out.len(), "peripheral manifests loaded");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_file_does_not_hide_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let put = |name: &str, body: &str| std::fs::write(dir.path().join(name), body).unwrap();
        put("a.yaml", "id: oem.a\ndisplay_name: A\ntransport: usb\n");
        put(
            "b.yaml",
            "id: oem.b\ndisplay_name: B\ntransport: carrier-pigeon\n",
        );
        put("c.yaml", "- not a mapping\n");
        put("d.txt", "id: oem.d\ndisplay_name: D\ntransport: usb\n");
        put("e.yaml", "id: oem.e\ndisplay_name: E\ntransport: serial\n");
        let ids: Vec<String> = load(dir.path()).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["oem.a", "oem.e"]);
        assert!(load(&dir.path().join("absent")).is_empty());
    }

    #[test]
    fn i2c_addresses_read_as_text_or_number() {
        let m: PeripheralManifest = serde_norway::from_str(
            "id: x\ndisplay_name: X\ntransport: serial\nextra:\n  i2c_addr_candidates: ['0x3c', 61, junk]\n",
        )
        .unwrap();
        assert_eq!(m.i2c_addresses(), [0x3C, 61]);
    }
}
