//! `GET /api/peripherals` and `POST /api/peripherals/scan`: every USB device,
//! camera and cellular modem on the node, probed at each request.

use ados_control_core::probe::offload;
use ados_hal_probe::probe::cameras::{discover_cameras, DiscoveredCamera};
use axum::Json;
use schemars::JsonSchema;
use serde::Serialize;

use super::modem::{self, Modem};
use super::usb::{self, categorize, UsbDevice};

/// One device the scan found.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ScannedPeripheral {
    pub name: String,
    /// `usb`, `cellular`, or the camera kind (`csi`, `usb`).
    #[serde(rename = "type")]
    pub kind: String,
    pub category: String,
    pub bus: String,
    pub address: String,
    pub rate_hz: i64,
    pub status: String,
    pub last_reading: String,
    /// Every node of a camera that exposes several under one name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_count: Option<usize>,
}

/// Every device of one scan.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct PeripheralScan(Vec<ScannedPeripheral>);

/// `GET /api/peripherals`.
pub async fn list_peripherals() -> Json<PeripheralScan> {
    Json(scan().await)
}

/// `POST /api/peripherals/scan`: the same scan, asked for by the operator.
pub async fn scan_peripherals() -> Json<PeripheralScan> {
    Json(scan().await)
}

async fn scan() -> PeripheralScan {
    let (usb, cameras, modem) =
        tokio::join!(usb::discover(), offload(discover_cameras), modem::detect());
    let mut out: Vec<_> = usb.iter().map(usb_entry).collect();
    out.extend(camera_entries(&cameras.unwrap_or_default()));
    out.extend(modem.as_ref().map(modem_entry));
    PeripheralScan(out)
}

fn entry(name: String, kind: &str, category: &str) -> ScannedPeripheral {
    ScannedPeripheral {
        name,
        kind: kind.to_string(),
        category: category.to_string(),
        bus: String::new(),
        address: String::new(),
        rate_hz: 0,
        status: "ok".to_string(),
        last_reading: String::new(),
        endpoints: None,
        endpoint_count: None,
    }
}

fn usb_entry(dev: &UsbDevice) -> ScannedPeripheral {
    let id = format!("{:04x}:{:04x}", dev.vid, dev.pid);
    let name = if dev.name.is_empty() {
        format!("USB {id}")
    } else {
        dev.name.clone()
    };
    // By id alone: a device only named like a camera is listed as one through
    // its video node.
    let category = categorize(dev.vid, dev.pid, "").1.peripheral();
    ScannedPeripheral {
        bus: format!("usb:{}:{}", dev.bus, dev.device),
        address: id,
        ..entry(name, "usb", category)
    }
}

/// One entry per camera name: a codec exposing five nodes is one device with
/// five endpoints.
fn camera_entries(cameras: &[DiscoveredCamera]) -> Vec<ScannedPeripheral> {
    let mut out: Vec<ScannedPeripheral> = Vec::new();
    for cam in cameras {
        if let Some(seen) = out.iter_mut().find(|e| e.name == cam.name) {
            let endpoints = seen.endpoints.get_or_insert_default();
            endpoints.push(cam.device_path.clone());
            seen.endpoint_count = Some(endpoints.len());
            continue;
        }
        let role = if cam.hardware_role.is_empty() {
            "camera"
        } else {
            &cam.hardware_role
        };
        out.push(ScannedPeripheral {
            bus: cam.device_path.clone(),
            address: cam.device_path.clone(),
            last_reading: cam.capabilities.join(", "),
            endpoints: Some(vec![cam.device_path.clone()]),
            endpoint_count: Some(1),
            ..entry(cam.name.clone(), &cam.camera_type, role)
        });
    }
    out
}

fn modem_entry(modem: &Modem) -> ScannedPeripheral {
    ScannedPeripheral {
        bus: "usb".to_string(),
        address: modem.ip_address.clone(),
        last_reading: format!(
            "Signal: {}% | {} | {}",
            modem.signal_strength, modem.operator, modem.connection_state
        ),
        ..entry(modem.name.clone(), "cellular", "compute")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_usb_device_is_listed_by_what_its_id_is() {
        let devices = usb::parse_lsusb(
            "Bus 001 Device 004: ID 1209:ad05 Sensor Hub\nBus 001 Device 005: ID ffff:0001\n",
        );
        let hub = serde_json::to_value(usb_entry(&devices[0])).unwrap();
        assert_eq!(
            hub,
            json!({
                "name": "Sensor Hub", "type": "usb", "category": "sensor",
                "bus": "usb:001:004", "address": "1209:ad05", "rate_hz": 0,
                "status": "ok", "last_reading": "",
            })
        );
        let unknown = usb_entry(&devices[1]);
        assert_eq!(unknown.name, "USB ffff:0001");
        assert_eq!(unknown.category, "compute");
    }

    #[test]
    fn camera_nodes_sharing_a_name_are_one_entry() {
        let cam = |name: &str, path: &str| DiscoveredCamera {
            name: name.into(),
            camera_type: "usb".into(),
            device_path: path.into(),
            capabilities: vec!["mjpeg".into(), "yuyv".into()],
            hardware_role: "camera".into(),
            ..Default::default()
        };
        let list = [
            cam("Cam", "/dev/video0"),
            cam("Other", "/dev/video2"),
            cam("Cam", "/dev/video1"),
        ];
        let out = camera_entries(&list);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].endpoint_count, Some(2));
        assert_eq!(out[0].address, "/dev/video0");
        assert_eq!(out[0].last_reading, "mjpeg, yuyv");
        let endpoints = out[0].endpoints.as_deref().unwrap();
        assert_eq!(endpoints, ["/dev/video0", "/dev/video1"]);
    }
}
