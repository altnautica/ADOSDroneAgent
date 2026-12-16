//! Perception-offload advertisement.

use super::*;

impl PluginIpcClient {
    /// Report the perception-offload link this plugin holds.
    ///
    /// The host writes it as the offload-link sidecar, which goes stale
    /// [`ados_protocol::offload_link::OFFLOAD_LINK_STALE_MS`] (20 s) after the
    /// last write, so a plugin keeps an active link counted by re-advertising at
    /// least every ~10 s, and advertises `paired: false` as soon as the link
    /// drops rather than waiting out the window. The optional strings must be
    /// 1..=256 printable bytes. The host stamps `paired` only when `target`
    /// accepts a TCP connection, and refuses the call while another plugin's
    /// link is fresh. Gated on `vision.offload.advertise`. The reply is
    /// `{ok: true, paired: <as stamped>}`.
    pub async fn offload_advertise(
        &self,
        advert: &OffloadAdvertisement,
    ) -> Result<Value, ClientError> {
        let opt = |v: &Option<String>| v.as_deref().map_or(Value::Nil, Value::from);
        let args = Value::Map(vec![
            (Value::from("paired"), Value::Boolean(advert.paired)),
            (
                Value::from("bearer_acceptable"),
                Value::Boolean(advert.bearer_acceptable),
            ),
            (Value::from("target"), opt(&advert.target)),
            (Value::from("device_id"), opt(&advert.device_id)),
            (Value::from("model_id"), opt(&advert.model_id)),
        ]);
        Ok(self
            .send_request("offload.advertise", "vision.offload.advertise", args)
            .await?
            .args)
    }
}
