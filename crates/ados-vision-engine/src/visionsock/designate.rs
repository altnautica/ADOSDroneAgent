//! The `vision.designate_track` request.

use std::sync::Arc;

use ados_protocol::vision_rpc;
use anyhow::{anyhow, Result};
use rmpv::Value;

use super::ok_map;
use crate::engine::{DesignationOrigin, VisionEngine};

/// Lock the named camera's tracker onto a specific box (the operator's
/// click-to-follow pick, or a plugin's), or onto the track the request names,
/// overriding the auto-lock. Only a camera the engine captures has a tracker
/// to lock, so any other camera id is refused rather than growing the tracker
/// map. The plugin host stamps every plugin's request with its `owner`, and
/// the control plane's click-to-follow route sends none: a request with an
/// owner is a plugin's designation, whose subject is never located unless it
/// carries the operator's on ([`VisionEngine::designate_as`]). The reply's
/// `continued` says whether it did.
pub(super) async fn handle(engine: &Arc<VisionEngine>, args: &Value) -> Result<Value> {
    let req = vision_rpc::decode_designate_track(args)?;
    if !engine.has_ring(&req.camera_id).await {
        return Err(anyhow!("no camera {} on this node", req.camera_id));
    }
    let taken = engine.designate_as(&req, origin(args)).await?;
    Ok(ok_map(&[
        ("designated", Value::Boolean(taken.track_id.is_some())),
        (
            "track_id",
            taken.track_id.map(Value::from).unwrap_or(Value::Nil),
        ),
        ("camera_id", Value::from(req.camera_id)),
        ("continued", Value::Boolean(taken.continued)),
    ]))
}

/// Who made the request: a plugin when it carries an owner field at all (the
/// host stamps one on every plugin request), the operator otherwise.
fn origin(args: &Value) -> DesignationOrigin {
    let owned = args.as_map().is_some_and(|m| {
        m.iter()
            .any(|(k, _)| k.as_str() == Some(vision_rpc::OWNER_FIELD))
    });
    if owned {
        DesignationOrigin::Plugin
    } else {
        DesignationOrigin::Operator
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MockBackend;
    use ados_protocol::framebus::FrameFormat;
    use ados_vision::tracker::TrackerConfig;

    /// An engine that has captured one frame of `cam-0`.
    async fn engine(tracker: bool) -> Arc<VisionEngine> {
        let e =
            VisionEngine::with_tracker(Box::new(MockBackend), 4, tracker, TrackerConfig::default());
        let timing = crate::ring::FrameTiming::host(0);
        e.publish_frame("cam-0", 1, timing, 2, 2, FrameFormat::Rgb24, &[0u8; 12])
            .await
            .unwrap();
        e
    }

    fn on(camera: &str) -> Value {
        // Mixed numeric encodings for the bbox fields exercise the coercion path.
        Value::Map(vec![
            (Value::from("camera_id"), Value::from(camera)),
            (
                Value::from("bbox"),
                Value::Map(vec![
                    (Value::from("x"), Value::F64(10.0)),
                    (Value::from("y"), Value::Integer(20.into())),
                    (Value::from("width"), Value::F32(30.0)),
                    (Value::from("height"), Value::F64(40.0)),
                ]),
            ),
            (Value::from("class_label"), Value::from("person")),
        ])
    }

    fn with(mut args: Value, key: &str, value: Value) -> Value {
        if let Value::Map(m) = &mut args {
            m.push((Value::from(key), value));
        }
        args
    }

    fn get(reply: &Value, key: &str) -> Value {
        reply
            .as_map()
            .unwrap()
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| panic!("no {key} in {reply}"))
    }

    #[tokio::test]
    async fn a_pick_locks_its_camera() {
        let e = engine(true).await;
        let reply = handle(&e, &on("cam-0")).await.unwrap();
        assert_eq!(get(&reply, "designated"), Value::Boolean(true));
        assert_eq!(get(&reply, "camera_id"), Value::from("cam-0"));
        assert_eq!(get(&reply, "continued"), Value::Boolean(false));
        assert_eq!(
            get(&reply, "track_id").as_u64(),
            e.current_track("cam-0").await
        );
    }

    #[tokio::test]
    async fn a_lease_holding_plugin_is_told_it_carries_the_operators_pick_on() {
        let e = engine(true).await;
        handle(&e, &on("cam-0")).await.unwrap();
        let ask = with(
            on("cam-0"),
            vision_rpc::CONTINUE_FIELD,
            Value::Boolean(true),
        );
        let ask = vision_rpc::with_designator(&ask, "com.example.follow", true);
        let reply = handle(&e, &ask).await.unwrap();
        assert_eq!(get(&reply, "continued"), Value::Boolean(true));
    }

    #[tokio::test]
    async fn every_refusal_says_why() {
        let err = |r: Result<Value>| r.unwrap_err().to_string();
        let e = engine(true).await;
        assert!(err(handle(&e, &on("ghost-cam")).await).contains("no camera"));
        assert_eq!(e.current_track("ghost-cam").await, None);
        let gone = with(on("cam-0"), "track_id", Value::from(77));
        assert_eq!(err(handle(&e, &gone).await), "track_gone");
        let no_box = Value::Map(vec![(Value::from("camera_id"), Value::from("cam-0"))]);
        assert!(handle(&e, &no_box).await.is_err());
        let off = engine(false).await;
        assert_eq!(err(handle(&off, &on("cam-0")).await), "tracker_off");
    }

    #[test]
    fn a_request_the_host_stamped_is_a_plugins() {
        let operator = on("main");
        assert_eq!(origin(&operator), DesignationOrigin::Operator);
        let plugin = vision_rpc::with_owner(&operator, "com.example.follow");
        assert_eq!(origin(&plugin), DesignationOrigin::Plugin);
        // Even an empty owner marks it: only the host writes the field.
        let empty = vision_rpc::with_owner(&operator, "");
        assert_eq!(origin(&empty), DesignationOrigin::Plugin);
    }
}
