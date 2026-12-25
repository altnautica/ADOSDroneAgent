//! Video block: the multi-process branch (no in-process pipeline). The verdict
//! itself is [`ados_protocol::video_status`].

use ados_protocol::video_status::{
    build_video_block_with, read_pipeline_outcome, resolve_mediamtx_ready,
};
use serde_json::json;
use serde_json::Map;
use serde_json::Value;

use crate::routes::video_streams::{read_legs, StreamLeg};

/// Build the consolidated-status `video` block for the multi-process case:
/// resolve the live mediamtx readiness once (the real loopback probes), read the
/// pipeline sidecar and the per-leg streams, and hand them to the shared pure
/// verdict. The recording block is always empty (no in-process recorder on this
/// daemon).
pub(crate) async fn build_video_block(
    resolved_profile: &str,
    wfb_status: &Option<Map<String, Value>>,
) -> Value {
    build_video_block_with(
        resolved_profile,
        wfb_status,
        resolve_mediamtx_ready().await,
        stream_entries(read_legs()),
        read_pipeline_outcome(),
    )
}

/// Each served leg with the agent's own same-origin WHEP + HLS proxy paths, for
/// the client's stream switcher. `live` is null until the leg is sampled.
pub(crate) fn stream_entries(legs: Vec<StreamLeg>) -> Vec<Value> {
    legs.into_iter()
        .map(|leg| {
            json!({
                "id": leg.id,
                "role": leg.role,
                "codec": leg.codec,
                "whepUrl": format!("/whep?camera={}", leg.id),
                "hls": format!("/hls/{}/index.m3u8", leg.id),
                "live": leg.live,
            })
        })
        .collect()
}
