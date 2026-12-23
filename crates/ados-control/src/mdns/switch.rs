//! Follows `discovery.mdns_enabled`: the node's record is published while the
//! setting is on and withdrawn when it goes off, without a restart.

use std::time::Duration;

use ados_protocol::shutdown::Shutdown;

/// How often the setting is read. The config snapshot behind it re-parses only
/// when the file changed.
const CHECK_INTERVAL: Duration = Duration::from_secs(3);

/// Hold an advert while `wanted` says so, until `stop`; dropping the advert
/// withdraws the record. `None` (the config cannot be read) keeps the last
/// answer, so a typo in the file never puts a hidden node back on the network.
/// A publish that fails is tried again on every check,
/// and its reason is logged only when it changes.
pub async fn follow<A>(
    wanted: impl Fn() -> Option<bool>,
    publish: impl Fn() -> Result<A, String>,
    stop: Shutdown,
) {
    let mut advert: Option<A> = None;
    let mut on = true;
    let mut failure: Option<String> = None;
    loop {
        let was_on = on;
        on = wanted().unwrap_or(on);
        if !on {
            if was_on {
                tracing::info!("mdns_advert_off: discovery.mdns_enabled is off");
            }
            advert = None;
            failure = None;
        } else if advert.is_none() {
            match publish() {
                Ok(published) => {
                    advert = Some(published);
                    failure = None;
                }
                Err(reason) => {
                    if failure.as_ref() != Some(&reason) {
                        tracing::warn!(reason = %reason, "mdns_advert_not_published");
                    }
                    failure = Some(reason);
                }
            }
        }
        tokio::select! {
            _ = stop.wait() => return,
            _ = tokio::time::sleep(CHECK_INTERVAL) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// Counts the records currently on the network.
    struct Record(Arc<AtomicUsize>);
    impl Record {
        fn publish(live: &Arc<AtomicUsize>) -> Self {
            live.fetch_add(1, Ordering::SeqCst);
            Self(live.clone())
        }
    }
    impl Drop for Record {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_record_follows_the_config_file_and_is_withdrawn_on_stop() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.yaml");
        let set = |v: bool| {
            std::fs::write(&cfg, format!("discovery:\n  mdns_enabled: {v}\n")).unwrap();
        };
        set(true);
        let live = Arc::new(AtomicUsize::new(0));
        let stop = Shutdown::new();
        let task = tokio::spawn(follow(
            {
                let cfg = cfg.clone();
                // Read with no cache age: the test's clock is paused.
                move || {
                    ados_control_core::config::config_snapshot(&cfg, Duration::ZERO).mdns_enabled
                }
            },
            {
                let live = live.clone();
                move || Ok(Record::publish(&live))
            },
            stop.clone(),
        ));
        let settle = || tokio::time::sleep(CHECK_INTERVAL + Duration::from_millis(100));
        settle().await;
        assert_eq!(live.load(Ordering::SeqCst), 1);
        set(false);
        settle().await;
        assert_eq!(live.load(Ordering::SeqCst), 0, "off withdraws the record");
        std::fs::write(&cfg, "discovery: [typo\n").unwrap();
        settle().await;
        assert_eq!(live.load(Ordering::SeqCst), 0, "a typo keeps it off");
        set(true);
        settle().await;
        settle().await;
        assert_eq!(live.load(Ordering::SeqCst), 1, "on again, one record only");
        stop.trigger();
        task.await.unwrap();
        assert_eq!(live.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_publish_that_failed_is_tried_again() {
        let tries = Arc::new(AtomicUsize::new(0));
        let live = Arc::new(AtomicUsize::new(0));
        let stop = Shutdown::new();
        let task = tokio::spawn(follow(
            || Some(true),
            {
                let (tries, live) = (tries.clone(), live.clone());
                move || match tries.fetch_add(1, Ordering::SeqCst) {
                    0 | 1 => Err("no hostname".to_string()),
                    _ => Ok(Record::publish(&live)),
                }
            },
            stop.clone(),
        ));
        tokio::time::sleep(CHECK_INTERVAL * 4).await;
        assert_eq!(live.load(Ordering::SeqCst), 1);
        assert_eq!(tries.load(Ordering::SeqCst), 3);
        stop.trigger();
        task.await.unwrap();
    }
}
