//! A host for wire tests that need a push stream or a vision engine reply the
//! test controls. Every method forwards to an unwired [`RealHost`] except the
//! vision streams, three vision request methods and the aux stream, which the
//! test scripts through the public fields.

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use ados_plugin_host::host::{AuxDatagramRx, FlightServices, HostError, HostResult, HostServices};
use ados_plugin_host::realhost::RealHost;
use rmpv::Value;
use tokio::sync::broadcast;

pub struct StubHost {
    pub real: RealHost,
    /// Frame descriptors pushed as if the vision engine sent them.
    pub frames: broadcast::Sender<Vec<u8>>,
    /// Detection batches pushed as if the vision engine sent them.
    pub detections: broadcast::Sender<Vec<u8>>,
    /// The `embeddings` flag of every detection subscribe the server routed.
    pub detection_embeddings: Mutex<Vec<bool>>,
    /// Aux application datagrams `(channel, payload)` pushed as if the radio
    /// service received them; every connection owns the stream.
    pub aux: broadcast::Sender<(u8, Vec<u8>)>,
}

impl StubHost {
    pub fn new() -> Self {
        Self {
            real: RealHost::new(),
            frames: broadcast::channel(256).0,
            detections: broadcast::channel(256).0,
            detection_embeddings: Mutex::new(Vec::new()),
            aux: broadcast::channel(64).0,
        }
    }
}

fn arg_str<'a>(args: &'a Value, key: &str) -> &'a str {
    match args {
        Value::Map(m) => m
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .and_then(|(_, v)| v.as_str())
            .unwrap_or(""),
        _ => "",
    }
}

impl FlightServices for StubHost {
    fn guided_setpoint_send(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.guided_setpoint_send(p, a)
    }
    fn rate_setpoint_send(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.rate_setpoint_send(p, a)
    }
    async fn flight_lease_acquire(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.flight_lease_acquire(p, a).await
    }
    fn flight_lease_release(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.flight_lease_release(p, a)
    }
    fn flight_goal_send(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.flight_goal_send(p, a)
    }
    fn flight_sticks_subscribe(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.flight_sticks_subscribe(p, a)
    }
}

impl HostServices for StubHost {
    // ---- scripted ----

    fn vision_subscribe_stream(
        &self,
        _plugin_id: &str,
        _camera_id: &str,
    ) -> Option<broadcast::Receiver<Vec<u8>>> {
        Some(self.frames.subscribe())
    }

    fn vision_subscribe_detection_stream(
        &self,
        _plugin_id: &str,
        _camera_id: &str,
        embeddings: bool,
    ) -> Option<broadcast::Receiver<Vec<u8>>> {
        self.detection_embeddings.lock().unwrap().push(embeddings);
        Some(self.detections.subscribe())
    }

    fn radio_aux_stream_subscribe_stream(
        &self,
        _plugin_id: &str,
        _session: u64,
    ) -> Result<Option<AuxDatagramRx>, HostError> {
        Ok(Some(self.aux.subscribe()))
    }

    fn aux_stream_owned_by(&self, _plugin_id: &str, _session: u64) -> bool {
        true
    }

    async fn vision_register_model(&self, _p: &str, _a: &Value) -> Result<HostResult, HostError> {
        Ok(Value::Map(vec![(
            Value::from("registered"),
            Value::Boolean(true),
        )]))
    }

    /// Echo the camera id with a fixed assigned track id, so the designate
    /// route is observable end to end.
    async fn vision_designate_track(&self, _p: &str, a: &Value) -> Result<HostResult, HostError> {
        Ok(Value::Map(vec![
            (Value::from("designated"), Value::Boolean(true)),
            (Value::from("track_id"), Value::from(42u64)),
            (
                Value::from("camera_id"),
                Value::from(arg_str(a, "camera_id")),
            ),
        ]))
    }

    /// Echo the lease with the plugin the host attributed it to.
    async fn vision_request_detection(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        Ok(Value::Map(vec![
            (
                Value::from("camera_id"),
                Value::from(arg_str(a, "camera_id")),
            ),
            (Value::from("detecting"), Value::Boolean(true)),
            (Value::from("owner"), Value::from(p)),
        ]))
    }

    // ---- forwarded to the unwired real host ----

    fn telemetry_state_stream(&self, p: &str) -> Option<broadcast::Receiver<Arc<Value>>> {
        self.real.telemetry_state_stream(p)
    }
    fn telemetry_extend(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.telemetry_extend(p, a)
    }
    fn mission_read(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.mission_read(p, a)
    }
    fn mavlink_send(
        &self,
        p: &str,
        a: &Value,
        caps: &BTreeSet<String>,
    ) -> Result<HostResult, HostError> {
        self.real.mavlink_send(p, a, caps)
    }
    fn msp_send(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.msp_send(p, a)
    }
    fn mavlink_tunnel_send(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.mavlink_tunnel_send(p, a)
    }
    fn mavlink_register_component(
        &self,
        p: &str,
        s: u64,
        a: &Value,
        caps: &BTreeSet<String>,
    ) -> Result<HostResult, HostError> {
        self.real.mavlink_register_component(p, s, a, caps)
    }
    async fn video_source_set(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.video_source_set(p, a).await
    }
    fn config_get(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.config_get(p, a)
    }
    async fn config_set(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.config_set(p, a).await
    }
    fn process_spawn(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.process_spawn(p, a)
    }
    fn display_page_set(&self, p: &str, s: u64, a: &Value) -> Result<HostResult, HostError> {
        self.real.display_page_set(p, s, a)
    }
    fn display_page_owned_by(&self, p: &str) -> bool {
        self.real.display_page_owned_by(p)
    }
    async fn gpio_output_set(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.gpio_output_set(p, a).await
    }
    async fn gpio_buzzer_beep(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.gpio_buzzer_beep(p, a).await
    }
    async fn radio_aux_stream_open(
        &self,
        p: &str,
        s: u64,
        a: &Value,
    ) -> Result<HostResult, HostError> {
        self.real.radio_aux_stream_open(p, s, a).await
    }
    async fn radio_aux_stream_close(
        &self,
        p: &str,
        s: u64,
        a: &Value,
    ) -> Result<HostResult, HostError> {
        self.real.radio_aux_stream_close(p, s, a).await
    }
    async fn radio_aux_stream_send(
        &self,
        p: &str,
        s: u64,
        a: &Value,
    ) -> Result<HostResult, HostError> {
        self.real.radio_aux_stream_send(p, s, a).await
    }
    async fn release_plugin(&self, p: &str) {
        self.real.release_plugin(p).await
    }
    async fn cloud_publish(
        &self,
        p: &str,
        a: &Value,
        caps: &BTreeSet<String>,
    ) -> Result<HostResult, HostError> {
        self.real.cloud_publish(p, a, caps).await
    }
    async fn cloud_records_put(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.cloud_records_put(p, a).await
    }
    async fn offload_advertise(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.offload_advertise(p, a).await
    }
    async fn node_info(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.node_info(p, a).await
    }
    async fn mdns_advertise(&self, p: &str, s: u64, a: &Value) -> Result<HostResult, HostError> {
        self.real.mdns_advertise(p, s, a).await
    }
    async fn mdns_browse(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.mdns_browse(p, a).await
    }
    async fn whep_offer(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.whep_offer(p, a).await
    }
    async fn whep_close(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.whep_close(p, a).await
    }
    async fn sensors_rig_write(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.sensors_rig_write(p, a).await
    }
    fn begin_session(&self, p: &str) -> u64 {
        self.real.begin_session(p)
    }
    async fn release_session(&self, p: &str, s: u64) {
        self.real.release_session(p, s).await
    }
    fn mavlink_subscribe_stream(
        &self,
        p: &str,
        name: &str,
    ) -> Option<broadcast::Receiver<Vec<u8>>> {
        self.real.mavlink_subscribe_stream(p, name)
    }
    fn msp_subscribe_stream(&self, p: &str) -> Option<broadcast::Receiver<Vec<u8>>> {
        self.real.msp_subscribe_stream(p)
    }
    fn button_subscribe_stream(&self, p: &str) -> Option<broadcast::Receiver<Vec<u8>>> {
        self.real.button_subscribe_stream(p)
    }
    fn display_zone_tap_stream(&self, p: &str) -> Option<broadcast::Receiver<Vec<u8>>> {
        self.real.display_zone_tap_stream(p)
    }
    async fn vision_read_model(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.vision_read_model(p, a).await
    }
    async fn vision_infer(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.vision_infer(p, a).await
    }
    async fn vision_publish_detection(
        &self,
        p: &str,
        a: &Value,
        caps: &BTreeSet<String>,
    ) -> Result<HostResult, HostError> {
        self.real.vision_publish_detection(p, a, caps).await
    }
    async fn camera_control_set(&self, p: &str, a: &Value) -> Result<HostResult, HostError> {
        self.real.camera_control_set(p, a).await
    }
}
