//! The survey adapter: a radio given the `survey` role dwells on each channel
//! in turn through the radio driver, counts its activity, and publishes the
//! ranking the hop target reads (`channel-survey.json`). Lower is quieter.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ados_protocol::shutdown::Shutdown;
use ados_radio_wire::{FwKind, Msg, RegMode, SurveyMsg};
use serde_json::{json, Value};

use super::client::{ClientError, RadiodClient};

/// Dwell per channel, milliseconds.
pub const SURVEY_DWELL_MS: u16 = 200;
/// A survey older than this is not used to rank channels.
pub const SURVEY_FRESH: Duration = Duration::from_secs(30);
/// Fixed reconnect cadence after a daemon or adapter failure, uncapped.
const RETRY: Duration = Duration::from_secs(3);
/// Name this loop gives itself in `Hello`.
const CLIENT: &str = "ados-radio-survey";

/// One channel's activity per second.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChannelActivity {
    pub cca_per_s: f64,
    pub false_alarm_per_s: f64,
    pub rx_frames_per_s: f64,
}

impl ChannelActivity {
    /// The activity of one dwell, or `None` for a zero-length dwell.
    pub fn from_dwell(r: &SurveyMsg) -> Option<Self> {
        let s = f64::from(r.dwell_ms) / 1000.0;
        (r.dwell_ms > 0).then(|| Self {
            cca_per_s: f64::from(r.cca) / s,
            false_alarm_per_s: f64::from(r.false_alarm) / s,
            rx_frames_per_s: f64::from(r.rx_frames) / s,
        })
    }

    /// The busy score the hop target ranks by: every detection the channel
    /// carried, decoded or not.
    pub fn score(&self) -> u32 {
        (self.cca_per_s + self.false_alarm_per_s).round() as u32
    }
}

/// The sidecar body for one pass.
pub fn survey_payload(adapter: &str, pass: &BTreeMap<u8, ChannelActivity>) -> Value {
    let channels: Vec<Value> = pass
        .iter()
        .map(|(ch, a)| {
            json!({
                "channel": ch,
                "cca_per_s": a.cca_per_s,
                "false_alarm_per_s": a.false_alarm_per_s,
                "rx_frames_per_s": a.rx_frames_per_s,
                "score": a.score(),
            })
        })
        .collect();
    json!({
        "version": ados_protocol::contracts::sidecar_version("channel-survey").unwrap_or(1),
        "wall_time_unix": ados_link_model::hop::now_unix(),
        "adapter": adapter,
        "dwell_ms": SURVEY_DWELL_MS,
        "channels": channels,
    })
}

/// The ranking a fresh survey sidecar holds, `(channel, score)` in channel
/// order; `None` when it is missing, stale against `now_unix`, or malformed.
pub fn ranking_from(body: &Value, now_unix: f64) -> Option<Vec<(u8, u32)>> {
    let at = body.get("wall_time_unix")?.as_f64()?;
    if now_unix - at > SURVEY_FRESH.as_secs_f64() || at > now_unix + 5.0 {
        return None;
    }
    let ranked: Vec<(u8, u32)> = body
        .get("channels")?
        .as_array()?
        .iter()
        .filter_map(|c| {
            let ch = u8::try_from(c.get("channel")?.as_u64()?).ok()?;
            let score = u32::try_from(c.get("score")?.as_u64()?).ok()?;
            Some((ch, score))
        })
        .collect();
    (!ranked.is_empty()).then_some(ranked)
}

/// The ranking the survey sidecar holds now, if fresh.
pub fn read_ranking() -> Option<Vec<(u8, u32)>> {
    let doc = ados_protocol::sidecar::read_fresh("channel-survey", std::time::SystemTime::now());
    ranking_from(&doc.fresh()?, ados_link_model::hop::now_unix())
}

/// Start the survey loop when `radio.adapters` gives an adapter the survey
/// role, over the standard channels the host's regulatory domain enables. The
/// survey only listens, so it runs without a pinned regulatory posture.
pub fn spawn_configured(cancel: Shutdown) {
    let cfg = ados_link_model::config::RadioAdaptersConfig::load_from(
        &ados_protocol::paths::config_path(),
    );
    let Some(bus_path) = cfg.path_for(ados_link_model::config::AdapterRole::Survey) else {
        return;
    };
    tokio::spawn(async move {
        let (enabled, _) = crate::adapter::global_channel_sets().await;
        let channels: Vec<u8> = crate::channel::standard_channels()
            .iter()
            .map(|&(c, _)| c)
            .filter(|c| enabled.is_empty() || enabled.contains(c))
            .collect();
        run_survey(
            super::backend::radiod_socket(),
            bus_path,
            channels,
            None,
            cancel,
        )
        .await;
    });
}

/// Survey `channels` on the adapter at `bus_path` until `cancel`, rewriting
/// the sidecar after every pass. Reconnects every [`RETRY`] on failure.
pub async fn run_survey(
    socket: String,
    bus_path: String,
    channels: Vec<u8>,
    regulatory: Option<[u8; 2]>,
    cancel: Shutdown,
) {
    if channels.is_empty() {
        return;
    }
    loop {
        tokio::select! {
            r = survey_session(&socket, &bus_path, &channels, regulatory) => {
                tracing::warn!(adapter = %bus_path, error = %r, "radio.survey.session_ended");
            }
            _ = cancel.wait() => return,
        }
        tokio::select! {
            _ = tokio::time::sleep(RETRY) => {}
            _ = cancel.wait() => return,
        }
    }
}

/// One connection's survey passes; returns why it ended.
async fn survey_session(
    socket: &str,
    bus_path: &str,
    channels: &[u8],
    regulatory: Option<[u8; 2]>,
) -> String {
    let (client, _pushes) = match RadiodClient::connect(socket, CLIENT).await {
        Ok(c) => c,
        Err(e) => return format!("connect: {e}"),
    };
    let id = match open(&client, bus_path, regulatory).await {
        Ok(id) => id,
        Err(e) => return e,
    };
    tracing::info!(adapter = %bus_path, ?channels, "radio.survey.started");
    let path = ados_protocol::paths::channel_survey_json();
    loop {
        let pass = match survey_pass(&client, id, channels).await {
            Ok(p) => p,
            Err(e) => return e,
        };
        if pass.is_empty() {
            return "no channel could be surveyed".into();
        }
        let started = Instant::now();
        if let Err(e) =
            crate::paths::write_sidecar(&path.to_string_lossy(), &survey_payload(bus_path, &pass))
        {
            tracing::warn!(error = %e, "radio.survey.write_failed");
        }
        tracing::debug!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            "radio.survey.pass"
        );
    }
}

/// Dwell once on every channel; one the driver refuses is left out.
async fn survey_pass(
    client: &RadiodClient,
    id: u32,
    channels: &[u8],
) -> Result<BTreeMap<u8, ChannelActivity>, String> {
    let mut pass = BTreeMap::new();
    for &number in channels {
        let req = Msg::Survey {
            id,
            number,
            width_mhz: 20,
            dwell_ms: SURVEY_DWELL_MS,
        };
        match client.request(req).await {
            Ok(Msg::SurveyResult(r)) => {
                if let Some(a) = ChannelActivity::from_dwell(&r) {
                    pass.insert(number, a);
                }
            }
            Err(ClientError::Refused { message, .. }) => {
                tracing::debug!(channel = number, %message, "radio.survey.channel_refused");
            }
            Ok(other) => return Err(format!("unexpected reply {:#04x}", other.type_byte())),
            Err(e) => return Err(format!("survey: {e}")),
        }
    }
    Ok(pass)
}

/// Open the adapter as its controller (a survey retunes it) and apply the
/// regulatory posture.
async fn open(
    client: &RadiodClient,
    bus_path: &str,
    regulatory: Option<[u8; 2]>,
) -> Result<u32, String> {
    let id = match client.request(Msg::ListAdapters).await {
        Ok(Msg::AdapterList(l)) => l
            .iter()
            .find(|a| a.bus_path == bus_path)
            .map(|a| a.id)
            .ok_or_else(|| format!("no adapter at {bus_path}"))?,
        other => return Err(format!("adapter list: {other:?}")),
    };
    let open = Msg::OpenAdapter {
        id,
        fw: FwKind::Normal,
        rx: true,
        tx: true,
    };
    match client.request(open).await {
        Ok(Msg::OpenAck { .. }) => {}
        other => return Err(format!("open: {other:?}")),
    }
    let (mode, country) = match regulatory {
        Some(c) => (RegMode::Pinned, c),
        None => (RegMode::Unrestricted, *b"00"),
    };
    match client
        .request(Msg::SetRegulatory { id, mode, country })
        .await
    {
        Ok(Msg::Ok { .. }) => Ok(id),
        other => Err(format!("regulatory: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::super::client::tests as peer;
    use super::*;
    use ados_radio_wire::{msg_type, ErrorCode};

    fn dwell(cca: u32, fa: u32, rx: u32) -> SurveyMsg {
        SurveyMsg {
            id: 1,
            number: 149,
            dwell_ms: 200,
            cca,
            false_alarm: fa,
            rx_frames: rx,
        }
    }

    #[test]
    fn a_dwell_becomes_per_second_activity_and_a_score() {
        let a = ChannelActivity::from_dwell(&dwell(40, 10, 6)).unwrap();
        assert_eq!(
            (a.cca_per_s, a.false_alarm_per_s, a.rx_frames_per_s),
            (200.0, 50.0, 30.0)
        );
        assert_eq!(a.score(), 250);
        assert!(ChannelActivity::from_dwell(&SurveyMsg {
            dwell_ms: 0,
            ..dwell(1, 1, 1)
        })
        .is_none());
    }

    #[tokio::test]
    async fn a_refused_channel_is_left_out_and_the_pass_goes_on() {
        let (client, _pushes, far) = peer::client(1 << 16);
        tokio::spawn(peer::serve(far, |m| match m {
            Msg::Survey { number: 153, .. } => vec![Msg::Error {
                request_type: msg_type::SURVEY,
                code: ErrorCode::RegulatoryRefused,
                message: "not permitted".into(),
            }],
            Msg::Survey { number, .. } => vec![Msg::SurveyResult(SurveyMsg {
                number,
                ..dwell(1, 0, 0)
            })],
            _ => vec![],
        }));
        let pass = survey_pass(&client, 1, &[149, 153, 157]).await.unwrap();
        assert_eq!(pass.keys().copied().collect::<Vec<_>>(), [149, 157]);
    }

    #[test]
    fn the_sidecar_round_trips_into_a_ranking_while_fresh() {
        let mut pass = BTreeMap::new();
        pass.insert(149, ChannelActivity::from_dwell(&dwell(40, 10, 0)).unwrap());
        pass.insert(157, ChannelActivity::from_dwell(&dwell(2, 0, 0)).unwrap());
        let body = survey_payload("1-1.2", &pass);
        let now = body["wall_time_unix"].as_f64().unwrap();
        assert_eq!(ranking_from(&body, now), Some(vec![(149, 250), (157, 10)]));
        assert_eq!(ranking_from(&body, now + 31.0), None, "stale");
        assert_eq!(
            ranking_from(&json!({"wall_time_unix": now, "channels": []}), now),
            None
        );
    }
}
