//! A follow judged by the drone's control frames, with no video on the air.

use super::*;
use ados_link_model::hop::build_presence_beacon;
use ados_link_model::hop::{build_hop_announce, HopTrigger};

/// A control port whose acks go nowhere, on an adapter that may tune anything.
struct QuietPort;

impl ControlPort for QuietPort {
    fn send_ack<'a>(&'a self, _frame: &'a [u8]) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async {})
    }

    fn permitted<'a>(
        &'a self,
        _iface: &'a str,
    ) -> Pin<Box<dyn Future<Output = std::collections::BTreeSet<u8>> + Send + 'a>> {
        Box::pin(async { std::collections::BTreeSet::new() })
    }
}

/// Follow a hop from 149 to 157 with a receive chain that decodes no video,
/// hearing `frame` a second after the retune. Returns every channel tuned.
async fn follow_hearing(frame: Option<&[u8]>) -> Vec<u8> {
    let key = test_key();
    let cache = GsPresenceCache::new();
    cache.record_peer("drone-a".into(), "drone".into(), 149, -50, 1);
    let setter = RecordingSetter::ok();
    let follower = HopFollower::new(
        setter.clone(),
        Arc::new(tokio::sync::Mutex::new(vec!["wlan1".to_string()])),
    );
    follower.set_valid_counter(SharedValidCounter::new());
    let announce = build_hop_announce(0, 157, HopTrigger::Reactive, &key);
    handle_control_frame_on(
        &QuietPort,
        &announce,
        &key,
        &cache,
        "gs-1",
        Some(&follower),
        SOLO,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    if let Some(frame) = frame {
        handle_control_frame_on(
            &QuietPort,
            frame,
            &key,
            &cache,
            "gs-1",
            Some(&follower),
            SOLO,
        )
        .await;
    }
    tokio::time::sleep(FOLLOW_VERIFY_WINDOW * 2).await;
    setter.calls().into_iter().map(|(_, ch)| ch).collect()
}

/// A drone with its camera off is heard by its beacons alone, and the ground
/// station stays with it.
#[tokio::test(start_paused = true)]
async fn a_beacon_from_the_new_channel_holds_the_follow() {
    let beacon = build_presence_beacon("drone-a", true, 157, 0, 9, &test_key());
    assert_eq!(follow_hearing(Some(&beacon)).await, [157]);
}

#[tokio::test(start_paused = true)]
async fn silence_or_someone_elses_word_does_not_hold_it() {
    let key = test_key();
    assert_eq!(follow_hearing(None).await, [157, 149]);
    // Sent before the hop.
    let old = build_presence_beacon("drone-a", true, 149, 0, 9, &key);
    assert_eq!(follow_hearing(Some(&old)).await, [157, 149]);
    // Another ground station's, and one nobody signed with the pair key.
    let ground = build_presence_beacon("gs-2", false, 157, 0, 9, &key);
    assert_eq!(follow_hearing(Some(&ground)).await, [157, 149]);
    let forged = build_presence_beacon("drone-a", true, 157, 0, 9, &[7u8; 32]);
    assert_eq!(follow_hearing(Some(&forged)).await, [157, 149]);
}
