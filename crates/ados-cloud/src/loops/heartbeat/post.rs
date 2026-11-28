//! The heartbeat POST and the cloud-link record its outcomes fold into.

/// What one `/agent/status` POST got back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeartbeatOutcome {
    /// Answered, with this HTTP status (2xx or not).
    Answered(u16),
    /// No answer: the transport error.
    Unanswered(String),
}

/// POST one heartbeat to `{convex}/agent/status` with `X-ADOS-Key`. Never
/// fatal: the outcome is logged and returned for the cloud-link sidecar.
pub async fn post_heartbeat(
    client: &reqwest::Client,
    convex_url: &str,
    api_key: &str,
    body: &serde_json::Value,
) -> HeartbeatOutcome {
    let url = format!("{}/agent/status", convex_url.trim_end_matches('/'));
    match client
        .post(&url)
        .header("X-ADOS-Key", api_key)
        .json(body)
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if resp.status().is_success() {
                tracing::debug!("cloud status sent");
            } else {
                tracing::warn!(status, "cloud status rejected");
            }
            HeartbeatOutcome::Answered(status)
        }
        Err(e) => {
            tracing::debug!(error = %e, "cloud heartbeat failed");
            HeartbeatOutcome::Unanswered(e.to_string())
        }
    }
}

/// Folds heartbeat outcomes into the cloud-link sidecar record.
#[derive(Debug, Default)]
pub struct CloudLinkTracker {
    last_ok_ms: Option<i64>,
    last_status: Option<u16>,
    last_error: Option<String>,
}

impl CloudLinkTracker {
    /// Record one POST outcome observed at `now_ms`.
    pub fn record(&mut self, outcome: &HeartbeatOutcome, now_ms: i64) {
        match outcome {
            HeartbeatOutcome::Answered(status) => {
                self.last_status = Some(*status);
                self.last_error = None;
                if (200..300).contains(status) {
                    self.last_ok_ms = Some(now_ms);
                }
            }
            HeartbeatOutcome::Unanswered(e) => {
                self.last_status = None;
                self.last_error = Some(e.clone());
            }
        }
    }

    /// The sidecar record for this tick.
    pub fn link(
        &self,
        paired: bool,
        cloud_url_set: bool,
        broker_connected: Option<bool>,
        now_ms: i64,
    ) -> ados_protocol::cloud_link::CloudLink {
        ados_protocol::cloud_link::CloudLink {
            version: ados_protocol::cloud_link::CLOUD_LINK_SIDECAR_VERSION,
            generated_at_ms: Some(now_ms),
            paired,
            cloud_url_set,
            broker_connected,
            last_heartbeat_ok_ms: self.last_ok_ms,
            last_heartbeat_status: self.last_status,
            last_heartbeat_error: self.last_error.clone(),
        }
    }
}
