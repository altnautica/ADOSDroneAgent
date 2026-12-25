//! When the operator last switched each plugin's skill on.
//!
//! A skill is on while its plugin's `active` setting reads true. The pilot
//! grants motion only to a skill switched on after the operator last took the
//! vehicle, so the host keeps the time of the switch and stamps it on every
//! `lease.acquire`. The plugin cannot move it: its own writes never set it and
//! its lease request cannot carry one. It lives in memory only, so after a
//! host restart no skill counts as switched on until the operator does it.

use super::*;

/// The setting that switches a plugin's skill on and off.
const ACTIVE_KEY: &str = "active";

/// Who asked for a config write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigWriter {
    /// The control socket: a ground station or an on-box surface.
    Operator,
    /// The plugin itself.
    Plugin,
}

impl ConfigStore {
    /// Whether `plugin_id`'s skill reads as on for the drone `agent_id`.
    pub(super) fn is_active(&self, plugin_id: &str, agent_id: &str) -> bool {
        python_bool(&self.get(plugin_id, ACTIVE_KEY, agent_id, Value::Nil))
    }

    /// Note the effect of one write by `writer` on the skill, which was on
    /// before it when `was_active`: an operator's off→on stamps the time, a
    /// skill that is off keeps none.
    pub(super) fn note_activation(
        &mut self,
        plugin_id: &str,
        agent_id: &str,
        was_active: bool,
        writer: ConfigWriter,
    ) {
        if !self.is_active(plugin_id, agent_id) {
            self.activated_ms.remove(plugin_id);
        } else if !was_active && writer == ConfigWriter::Operator {
            self.activated_ms
                .insert(plugin_id.to_owned(), host_mono_ms());
        }
    }
}

/// Host CLOCK_MONOTONIC in milliseconds, which every process on the host
/// shares.
fn host_mono_ms() -> u64 {
    ados_protocol::framebus::mono_ns() / 1_000_000
}

impl RealHost {
    /// When the operator last switched `plugin_id`'s skill on (host
    /// CLOCK_MONOTONIC, ms), while it is still on.
    pub(super) fn activated_ms(&self, plugin_id: &str) -> Option<u64> {
        self.config
            .lock()
            .expect("config mutex poisoned")
            .activated_ms
            .get(plugin_id)
            .copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLUGIN: &str = "com.example.follow";

    fn map(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(k, v)| (Value::from(k), v))
                .collect(),
        )
    }

    async fn operator_sets(host: &RealHost, value: impl Into<Value>) {
        host.apply_config_set(PLUGIN, ACTIVE_KEY, value.into(), "drone")
            .await
            .unwrap();
    }

    async fn plugin_sets(host: &RealHost, value: bool) {
        let args = map(vec![
            ("key", Value::from(ACTIVE_KEY)),
            ("value", Value::from(value)),
        ]);
        host.config_set(PLUGIN, &args).await.unwrap();
    }

    #[tokio::test]
    async fn an_operator_switching_the_skill_on_stamps_the_time() {
        let host = RealHost::new();
        assert_eq!(host.activated_ms(PLUGIN), None);
        let before = host_mono_ms();
        operator_sets(&host, true).await;
        let at = host.activated_ms(PLUGIN).expect("stamped");
        assert!((before..=host_mono_ms()).contains(&at));

        // Writing true over true is not a new switch.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        operator_sets(&host, true).await;
        assert_eq!(host.activated_ms(PLUGIN), Some(at));

        // Off and on again is.
        operator_sets(&host, false).await;
        assert_eq!(host.activated_ms(PLUGIN), None);
        operator_sets(&host, true).await;
        assert!(host.activated_ms(PLUGIN).expect("stamped") > at);
    }

    #[tokio::test]
    async fn a_plugin_cannot_switch_itself_on() {
        let host = RealHost::new();
        plugin_sets(&host, true).await;
        assert_eq!(host.activated_ms(PLUGIN), None);

        // Nor renew an operator's switch by toggling the setting itself.
        operator_sets(&host, false).await;
        operator_sets(&host, true).await;
        assert!(host.activated_ms(PLUGIN).is_some());
        plugin_sets(&host, false).await;
        plugin_sets(&host, true).await;
        assert_eq!(host.activated_ms(PLUGIN), None);
    }

    #[tokio::test]
    async fn clearing_the_setting_switches_the_skill_off() {
        let host = RealHost::new();
        operator_sets(&host, true).await;
        operator_sets(&host, Value::Nil).await;
        assert_eq!(host.activated_ms(PLUGIN), None);
    }

    #[tokio::test]
    async fn a_host_restart_forgets_the_switch_but_not_the_setting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plugin-config.json");
        let host = RealHost::new().with_config_persistence(path.clone());
        operator_sets(&host, true).await;
        assert!(host.activated_ms(PLUGIN).is_some());

        let reborn = RealHost::new().with_config_persistence(path);
        assert!(reborn.config.lock().unwrap().is_active(PLUGIN, ""));
        assert_eq!(reborn.activated_ms(PLUGIN), None);
        // The setting is still on, so writing it again is no new switch.
        operator_sets(&reborn, true).await;
        assert_eq!(reborn.activated_ms(PLUGIN), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_lease_request_carries_the_hosts_stamp_and_never_the_plugins() {
        use crate::pilot_client::{tests as pilot, PilotClient};
        use ados_protocol::pilot::Request;

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pilot.sock");
        let mut requests = pilot::fake_pilot(sock.clone(), true).await;
        let client = PilotClient::spawn(
            sock,
            Arc::new(crate::handlers::EventBus::new()),
            ados_protocol::simclock::Clock::wall(),
        );
        pilot::ready(&client).await;
        let host = RealHost::new().with_pilot(client);
        let forged = map(vec![
            ("skill_id", Value::from("follow-me")),
            ("kind", Value::from("motion")),
            ("activated_ms", Value::from(u64::MAX)),
        ]);

        plugin_sets(&host, true).await;
        host.flight_lease_acquire(PLUGIN, &forged).await.unwrap();
        let Request::LeaseAcquire { activated_ms, .. } = pilot::next_non_sub(&mut requests).await
        else {
            panic!("not a lease request")
        };
        assert_eq!(activated_ms, None);

        operator_sets(&host, false).await;
        operator_sets(&host, true).await;
        host.flight_lease_acquire(PLUGIN, &forged).await.unwrap();
        let Request::LeaseAcquire { activated_ms, .. } = pilot::next_non_sub(&mut requests).await
        else {
            panic!("not a lease request")
        };
        assert!(activated_ms.is_some());
        assert_eq!(activated_ms, host.activated_ms(PLUGIN));
    }
}
